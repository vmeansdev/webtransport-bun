use super::{ca_pem_fingerprint, EndpointShape, PoolKey};
use crate::limits::Limits;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

fn shape(idle: u64, keep_alive: u64, qpack: u64, limits: &Limits) -> EndpointShape {
    EndpointShape::new(idle, keep_alive, qpack, limits)
}

fn default_shape() -> EndpointShape {
    shape(30_000, 10_000, 0, &Limits::default())
}

fn key_with(ca_pem: Option<&str>, pinned: bool, insecure: bool, shape: EndpointShape) -> PoolKey {
    PoolKey {
        scheme: "https".to_string(),
        host: "example.test".to_string(),
        port: 443,
        sni: Some("example.test".to_string()),
        insecure_skip_verify: insecure,
        has_pinned_hashes: pinned,
        ca_pem_fingerprint: ca_pem_fingerprint(ca_pem),
        require_unreliable: false,
        congestion: crate::client::CongestionControlMode::Default,
        shape,
    }
}

fn key(ca_pem: Option<&str>, pinned: bool, insecure: bool) -> PoolKey {
    key_with(ca_pem, pinned, insecure, default_shape())
}

fn hash_of(key: &PoolKey) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn pool_key_keeps_trust_domains_separate() {
    assert_eq!(
        ca_pem_fingerprint(Some("ca-a")),
        Some([
            213, 249, 184, 142, 30, 39, 207, 250, 238, 22, 159, 32, 60, 245, 83, 113, 79, 173, 239,
            49, 106, 123, 54, 99, 27, 110, 51, 157, 146, 252, 189, 138
        ])
    );
    assert_eq!(
        key(Some("ca-a"), false, false),
        key(Some("ca-a"), false, false)
    );
    assert_ne!(
        key(Some("ca-a"), false, false),
        key(Some("ca-b"), false, false)
    );
    assert_ne!(key(None, false, false), key(Some("ca-a"), false, false));
    assert_ne!(key(None, false, false), key(None, true, false));
    assert_ne!(key(None, false, false), key(None, false, true));
}

#[test]
fn pool_key_separates_every_endpoint_shaping_option() {
    let base = key(None, false, false);
    let d = Limits::default();
    let variants: Vec<(&str, EndpointShape)> = vec![
        ("idle timeout", shape(45_000, 10_000, 0, &d)),
        ("keep-alive", shape(30_000, 5_000, 0, &d)),
        ("qpack capacity", shape(30_000, 10_000, 4096, &d)),
        (
            "stream receive window",
            shape(
                30_000,
                10_000,
                0,
                &Limits {
                    stream_receive_window: Some(64 * 1024),
                    ..d.clone()
                },
            ),
        ),
        (
            "receive window",
            shape(
                30_000,
                10_000,
                0,
                &Limits {
                    receive_window: Some(8 << 20),
                    ..d.clone()
                },
            ),
        ),
        (
            "send window",
            shape(
                30_000,
                10_000,
                0,
                &Limits {
                    send_window: Some(8 << 20),
                    ..d.clone()
                },
            ),
        ),
        (
            "bidi stream cap",
            shape(
                30_000,
                10_000,
                0,
                &Limits {
                    max_streams_per_session_bidi: 7,
                    ..d.clone()
                },
            ),
        ),
        (
            "uni stream cap",
            shape(
                30_000,
                10_000,
                0,
                &Limits {
                    max_streams_per_session_uni: 7,
                    ..d.clone()
                },
            ),
        ),
    ];
    for (label, other) in variants {
        let other_key = key_with(None, false, false, other);
        assert_ne!(base, other_key, "{label} must separate pooled endpoints");
    }
}

#[test]
fn pool_key_shares_equivalent_effective_settings() {
    let d = Limits::default();
    // Explicitly passing the default for a window equals leaving it unset.
    let a = key_with(None, false, false, shape(30_000, 10_000, 0, &d));
    for explicit in [
        Limits {
            stream_receive_window: Some(d.max_queued_bytes_per_stream),
            ..d.clone()
        },
        Limits {
            receive_window: Some(d.max_queued_bytes_per_session),
            ..d.clone()
        },
        Limits {
            send_window: Some(d.max_queued_bytes_per_session),
            ..d.clone()
        },
    ] {
        let b = key_with(None, false, false, shape(30_000, 10_000, 0, &explicit));
        assert_eq!(a, b);
        assert_eq!(hash_of(&a), hash_of(&b));
    }

    // Stream caps that quinn clamps to the same value share an endpoint.
    let over = Limits {
        max_streams_per_session_bidi: 70_000,
        ..d.clone()
    };
    let way_over = Limits {
        max_streams_per_session_bidi: u64::MAX,
        ..d.clone()
    };
    assert_eq!(
        key_with(None, false, false, shape(30_000, 10_000, 0, &over)),
        key_with(None, false, false, shape(30_000, 10_000, 0, &way_over)),
    );

    // Keep-alive is clamped to idle/2 and ignored entirely without an idle
    // timeout, so those spellings are the same endpoint.
    assert_eq!(
        key_with(None, false, false, shape(30_000, 15_000, 0, &d)),
        key_with(None, false, false, shape(30_000, 90_000, 0, &d)),
    );
    assert_eq!(
        key_with(None, false, false, shape(0, 5_000, 0, &d)),
        key_with(None, false, false, shape(0, 0, 0, &d)),
    );
}

#[tokio::test]
async fn pool_admission_respects_both_caps_and_evicts_only_the_failed_identity() {
    // Pool metrics are process-global. Run this exact test alone in a child.
    const CHILD: &str = "WT_POOL_METRICS_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let capture_path =
            std::env::temp_dir().join(format!("wt-pool-test-{}.log", std::process::id()));
        let capture = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&capture_path)
            .unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity", "--test-threads=1"])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::from(capture.try_clone().unwrap()))
            .stderr(std::process::Stdio::from(capture))
            .spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                let output = std::fs::read_to_string(&capture_path).unwrap();
                std::fs::remove_file(&capture_path).unwrap();
                let diagnostic = output
                    .lines()
                    .filter(|line| !line.starts_with("test ") && !line.starts_with("running "))
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    status.success(),
                    "isolated pool test failed: {status}\n{diagnostic}"
                );
                return;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                std::fs::remove_file(&capture_path).unwrap();
                panic!("isolated pool test timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    use super::{now_ms, pool_metrics_snapshot, ClientPoolManager, PoolEntry};
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    let pool = Arc::new(ClientPoolManager::new());
    let make_endpoint = || {
        wtransport::Endpoint::client(crate::client::insecure_loopback_client_config().unwrap())
            .unwrap()
    };
    let occupied = Arc::new(PoolEntry {
        endpoint: make_endpoint(),
        active_refs: AtomicU64::new(500),
        last_used_ms: AtomicU64::new(now_ms()),
    });
    let base = key(None, false, true);
    {
        let mut entries = pool.entries.lock().unwrap();
        // One live endpoint suffices to model the occupied table without
        // allocating a separate UDP socket for every synthetic compatibility key.
        for port in 1..=256 {
            entries.insert(
                PoolKey {
                    port,
                    ..base.clone()
                },
                occupied.clone(),
            );
        }
    }
    let refusal = pool
        .acquire_connect(base.clone(), "invalid", 500, || {
            panic!("must refuse before allocation")
        })
        .await
        .err()
        .unwrap();
    assert_eq!(
        refusal.to_string(),
        "E_LIMIT_EXCEEDED: connection pool full"
    );
    let known = PoolKey { port: 1, ..base };
    let capped = pool
        .acquire_connect(known.clone(), "invalid", 500, || panic!("must reuse"))
        .await
        .err()
        .unwrap();
    assert_eq!(
        capped.to_string(),
        "E_LIMIT_EXCEEDED: max sessions per pool key"
    );
    assert_eq!(occupied.active_refs.load(Ordering::SeqCst), 500);
    occupied.active_refs.store(499, Ordering::SeqCst);
    // A malformed URL fails locally after acquisition, with no network I/O.
    let before = pool_metrics_snapshot();
    let failure = pool
        .acquire_connect(known.clone(), "invalid", 500, || panic!("must hit"))
        .await
        .err()
        .unwrap();
    assert!(
        failure.code == crate::error::WtCode::EInternal
            && failure.detail.starts_with("codeless: invalid URL: "),
        "pooled hit must fail URL parsing: {failure}"
    );
    let hit = pool_metrics_snapshot();
    assert_eq!(hit.hits, before.hits + 1);
    assert_eq!(hit.misses, before.misses);
    assert_eq!(occupied.active_refs.load(Ordering::SeqCst), 499);
    assert!(!pool.entries.lock().unwrap().contains_key(&known));
    let miss_failure = pool
        .acquire_connect(known.clone(), "invalid", 500, || Ok(make_endpoint()))
        .await
        .err()
        .expect("invalid URL must fail after creating endpoint");
    assert!(
        miss_failure.code == crate::error::WtCode::EInternal
            && miss_failure.detail.starts_with("codeless: invalid URL: "),
        "pooled miss must fail URL parsing: {miss_failure}"
    );
    let miss = pool_metrics_snapshot();
    assert_eq!(miss.hits, hit.hits);
    assert_eq!(miss.misses, hit.misses + 1);
    assert!(!pool.entries.lock().unwrap().contains_key(&known));
    let replacement = Arc::new(PoolEntry {
        endpoint: make_endpoint(),
        active_refs: AtomicU64::new(1),
        last_used_ms: AtomicU64::new(now_ms()),
    });
    pool.entries
        .lock()
        .unwrap()
        .insert(known.clone(), replacement.clone());
    let old_refs = occupied.active_refs.load(Ordering::SeqCst);
    pool.release_failed_entry(&known, &occupied);
    assert_eq!(occupied.active_refs.load(Ordering::SeqCst), old_refs - 1);
    assert!(Arc::ptr_eq(
        &pool.entries.lock().unwrap()[&known],
        &replacement
    ));
    assert_eq!(replacement.active_refs.load(Ordering::SeqCst), 1);
}

/// A connect that is dropped or panics while it waits must give its reference
/// back, or the entry counts as busy for ever.
#[tokio::test]
async fn a_pooled_connect_that_is_dropped_releases_its_reference() {
    use std::sync::{atomic::Ordering, Arc};
    let pool = Arc::new(super::ClientPoolManager::new());
    let key = key(None, false, true);
    // Bound and silent, so the handshake cannot finish.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", silent.local_addr().unwrap());
    let connect = pool.acquire_connect(key.clone(), &url, 60_000, || {
        let config = crate::client::insecure_loopback_client_config()?;
        wtransport::Endpoint::client(config)
            .map_err(|e| crate::error::WtError::foreign(e.to_string()))
    });
    let wait = std::time::Duration::from_millis(50);
    assert!(tokio::time::timeout(wait, connect).await.is_err());
    let entries = pool.entries.lock().unwrap();
    let refs = entries[&key].active_refs.load(Ordering::SeqCst);
    assert_eq!(refs, 0, "the dropped connect released its reference");
}

#[tokio::test]
async fn a_poisoned_pool_still_connects() {
    let pool = std::sync::Arc::new(super::ClientPoolManager::new());
    crate::panic_guard::poison(&pool.entries);
    let refused = pool
        .acquire_connect(key(None, false, true), "https://127.0.0.1:1/", 50, || {
            Err(crate::error::WtError::foreign("endpoint probe".to_string()))
        })
        .await;
    let error = refused.err().expect("the probe endpoint fails").to_string();
    assert_eq!(error, "E_INTERNAL: codeless: endpoint probe");
}

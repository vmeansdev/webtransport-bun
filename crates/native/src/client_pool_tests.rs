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
        congestion: "default".to_string(),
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
    let explicit = Limits {
        stream_receive_window: Some(d.max_queued_bytes_per_stream),
        receive_window: Some(d.max_queued_bytes_per_session),
        send_window: Some(d.max_queued_bytes_per_session),
        ..d.clone()
    };
    let a = key_with(None, false, false, shape(30_000, 10_000, 0, &d));
    let b = key_with(None, false, false, shape(30_000, 10_000, 0, &explicit));
    assert_eq!(a, b);
    assert_eq!(hash_of(&a), hash_of(&b));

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

//! How a client options object parses, and the codes its refusals carry for a
//! caller of the addon that skips the facade.

use super::*;
use serde_json::json;

fn pins(entries: serde_json::Value) -> serde_json::Value {
    json!({ "serverCertificateHashes": entries })
}

#[test]
fn a_sha_256_pin_of_32_bytes_is_read_as_given() {
    let digest: Vec<u8> = (0..32).collect();
    let trust = client_trust(&pins(json!([{ "algorithm": "sha-256", "value": digest }])))
        .expect("a well-formed pin parses");
    let expected: [u8; 32] = std::array::from_fn(|i| i as u8);
    assert_eq!(trust, ClientTrust::Pinned(vec![expected]));
}

#[test]
fn certificate_hash_refusals_carry_their_stable_codes() {
    let cases = [
        (
            json!([{ "algorithm": "sha-1", "value": vec![0u8; 32] }]),
            "E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm \"sha-256\", got \"sha-1\"",
        ),
        (
            json!([{ "value": vec![0u8; 32] }]),
            "E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm \"sha-256\", got \"\"",
        ),
        (
            json!([{ "algorithm": "sha-256", "value": "AA==" }]),
            "E_INVALID_ARGUMENT: serverCertificateHashes entry value must be a byte-array",
        ),
        (
            json!([{ "algorithm": "sha-256", "value": vec![0u8; 31] }]),
            "E_INVALID_ARGUMENT: serverCertificateHashes value must be 32-byte SHA-256",
        ),
        (
            json!([{ "algorithm": "sha-256", "value": vec![256u16; 32] }]),
            "E_INVALID_ARGUMENT: serverCertificateHashes entry value must be a byte-array",
        ),
    ];
    for (entries, expected) in cases {
        let error = match client_trust(&pins(entries)) {
            Ok(_) => panic!("{expected}: the entry was accepted"),
            Err(error) => error,
        };
        assert_eq!(
            error.to_string(),
            expected,
            "a certificate hash refusal carries the wrong code"
        );
    }
}

/// Read as "no pins", a malformed list would fall back to the platform roots.
#[test]
fn a_certificate_hash_list_that_is_not_an_array_is_refused() {
    for value in [json!({}), json!("AA=="), json!(5)] {
        let error = client_trust(&pins(value)).expect_err("a malformed list was accepted");
        assert_eq!(
            error.to_string(),
            "E_INVALID_ARGUMENT: serverCertificateHashes must be an array"
        );
    }
}

#[test]
fn a_trust_option_of_the_wrong_type_is_refused_not_dropped() {
    let cases = [
        (json!({ "tls": 5 }), "tls must be an object"),
        (
            json!({ "tls": { "insecureSkipVerify": "no" } }),
            "tls.insecureSkipVerify must be a boolean",
        ),
        (
            json!({ "tls": { "caPem": [45] } }),
            "tls.caPem must be a string",
        ),
    ];
    for (opts, expected) in cases {
        let error = client_trust(&opts).expect_err("a malformed option was accepted");
        assert_eq!(error.to_string(), format!("E_INVALID_ARGUMENT: {expected}"));
    }
}

#[test]
fn a_connect_option_of_the_wrong_type_is_refused() {
    let cases = [
        (
            json!({ "allowPooling": 1 }),
            "allowPooling must be a boolean",
        ),
        (
            json!({ "requireUnreliable": "yes" }),
            "requireUnreliable must be a boolean",
        ),
        (json!({ "enable0Rtt": [] }), "enable0Rtt must be a boolean"),
        (
            json!({ "enableDynamicQpack": 1 }),
            "enableDynamicQpack must be a boolean",
        ),
        (
            json!({ "tls": { "serverName": 5 } }),
            "tls.serverName must be a string",
        ),
    ];
    for (opts, expected) in cases {
        let error = client_config(&opts).expect_err("a malformed option was accepted");
        assert_eq!(error.to_string(), format!("E_INVALID_ARGUMENT: {expected}"));
    }
}

#[test]
fn each_trust_input_alone_selects_its_model() {
    let pin = json!([{ "algorithm": "sha-256", "value": vec![7u8; 32] }]);
    let cases = [
        (json!({}), ClientTrust::Platform),
        (
            json!({ "tls": { "insecureSkipVerify": false } }),
            ClientTrust::Platform,
        ),
        // An empty caPem is no CA, so it does not conflict with skip-verify.
        (
            json!({ "tls": { "insecureSkipVerify": true, "caPem": "" } }),
            ClientTrust::Insecure,
        ),
        (
            json!({ "tls": { "caPem": "PEM" } }),
            ClientTrust::CaRoots("PEM".to_string()),
        ),
        (
            json!({ "tls": { "insecureSkipVerify": false }, "serverCertificateHashes": pin }),
            ClientTrust::Pinned(vec![[7u8; 32]]),
        ),
        // An empty pin list is no pin.
        (
            json!({ "tls": { "caPem": "PEM" }, "serverCertificateHashes": [] }),
            ClientTrust::CaRoots("PEM".to_string()),
        ),
    ];
    for (opts, expected) in cases {
        let trust = client_trust(&opts).expect("a single trust input is accepted");
        assert_eq!(trust, expected, "{opts}");
    }
}

#[test]
fn two_trust_inputs_together_are_refused_in_the_facade_words() {
    let pin = json!([{ "algorithm": "sha-256", "value": vec![7u8; 32] }]);
    let cases = [
        (
            json!({ "tls": { "insecureSkipVerify": true, "caPem": "PEM" } }),
            "E_INVALID_ARGUMENT: tls.caPem and tls.insecureSkipVerify are mutually exclusive",
        ),
        (
            json!({ "tls": { "caPem": "PEM" }, "serverCertificateHashes": pin }),
            "E_INVALID_ARGUMENT: serverCertificateHashes and tls.caPem are mutually exclusive",
        ),
        (
            json!({ "tls": { "insecureSkipVerify": true }, "serverCertificateHashes": pin }),
            "E_INVALID_ARGUMENT: serverCertificateHashes and tls.insecureSkipVerify are mutually exclusive",
        ),
        // All three: the CA and skip-verify pair is checked first, as the
        // facade checks `tls` before the pins.
        (
            json!({ "tls": { "insecureSkipVerify": true, "caPem": "PEM" }, "serverCertificateHashes": pin }),
            "E_INVALID_ARGUMENT: tls.caPem and tls.insecureSkipVerify are mutually exclusive",
        ),
        // A malformed pin is reported before the pair it would form.
        (
            json!({ "tls": { "caPem": "PEM" }, "serverCertificateHashes": [{ "algorithm": "sha-1", "value": [] }] }),
            "E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm \"sha-256\", got \"sha-1\"",
        ),
    ];
    for (opts, expected) in cases {
        let error = match client_trust(&opts) {
            Ok(trust) => panic!("{opts}: mixed trust was accepted as {trust:?}"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), expected, "{opts}");
    }
}

/// The connect and the 0-RTT vault refuse mixed trust alike.
#[test]
fn a_connect_and_the_vault_refuse_mixed_trust() {
    let opts = json!({
        "tls": { "insecureSkipVerify": true },
        "serverCertificateHashes": [{ "algorithm": "sha-256", "value": vec![7u8; 32] }],
    });
    let expected = "E_INVALID_ARGUMENT: serverCertificateHashes and tls.insecureSkipVerify are mutually exclusive";
    let connect = client_config(&opts).expect_err("a connect refuses mixed trust");
    assert_eq!(connect.to_string(), expected);
    let vault = crate::zero_rtt_napi::export_zero_rtt_vault(opts.to_string(), None)
        .expect_err("the vault refuses mixed trust");
    assert_eq!(vault.reason, expected);
}

#[test]
fn parse_client_options_rejects_invalid_json() {
    let err = client_options_from_json("{")
        .expect_err("expected invalid JSON")
        .to_string();
    assert!(err.starts_with("E_INTERNAL:"), "{err}");
    assert!(err.contains("client options JSON"), "{err}");
}

#[test]
fn client_limits_come_from_the_parsed_options_with_the_limits_errors() {
    let limits = client_limits(&json!({ "limits": { "maxDatagramSize": 900 } }))
        .expect("valid limits")
        .0;
    assert_eq!(limits.max_datagram_size, 900);
    assert_eq!(
        client_limits(&json!({}))
            .expect("defaults")
            .0
            .max_datagram_size,
        crate::limits::Limits::default().max_datagram_size
    );
    assert_eq!(
        client_limits(&json!({ "limits": 5 }))
            .expect_err("not an object")
            .to_string(),
        "E_INVALID_ARGUMENT: limits must be an object"
    );
    let err = client_limits(&json!({ "limits": { "maxDatagramSize": -1 } }))
        .expect_err("below the floor")
        .to_string();
    assert!(err.starts_with("E_INVALID_ARGUMENT:"), "{err}");
}

/// The connect timeouts keep today's client defaults: handshake 10 s, idle
/// 30 s, keep-alive idle/3 when absent, and an explicit 0 keep-alive is 0.
#[test]
fn client_timeouts_keep_their_defaults_and_an_explicit_zero_keep_alive() {
    for (handshake, handshake_ms) in [(None, 10_000), (Some(2_500), 2_500)] {
        for (idle, idle_ms) in [(None, 30_000), (Some(9_000), 9_000)] {
            for (keep_alive, keep_alive_ms) in [(None, idle_ms / 3), (Some(0), 0), (Some(700), 700)]
            {
                let mut limits = serde_json::Map::new();
                for (key, value) in [
                    ("handshakeTimeoutMs", handshake),
                    ("idleTimeoutMs", idle),
                    ("keepAliveIntervalMs", keep_alive),
                ] {
                    if let Some(value) = value {
                        limits.insert(key.to_string(), json!(value));
                    }
                }
                let case = format!("{handshake:?}/{idle:?}/{keep_alive:?}");
                let opts = if limits.is_empty() {
                    json!({})
                } else {
                    json!({ "limits": limits })
                };
                let t = client_limits(&opts).expect("valid limits").1;
                assert_eq!(
                    (t.handshake_ms, t.idle_ms, t.keep_alive_ms),
                    (handshake_ms, idle_ms, keep_alive_ms),
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn parse_congestion_control_maps_supported_values() {
    let throughput = congestion_control(&json!({ "congestionControl": "throughput" }))
        .expect("throughput should parse");
    assert_eq!(throughput, CongestionControlMode::Throughput);

    let low_latency = congestion_control(&json!({ "congestionControl": "low-latency" }))
        .expect("low-latency should parse");
    assert_eq!(low_latency, CongestionControlMode::LowLatency);

    let named_default = congestion_control(&json!({ "congestionControl": "default" }))
        .expect("the default's name should parse");
    assert_eq!(named_default, CongestionControlMode::Default);

    let default_mode = congestion_control(&json!({})).expect("default should parse");
    assert_eq!(default_mode, CongestionControlMode::Default);
}

#[test]
fn an_unknown_congestion_control_is_refused() {
    let err = congestion_control(&json!({ "congestionControl": "warp-speed" }))
        .expect_err("unknown mode must be rejected");
    assert_eq!(
        err.to_string(),
        "E_INVALID_ARGUMENT: congestionControl must be \"default\", \"throughput\", or \"low-latency\", got \"warp-speed\"",
        "an unknown congestionControl is a malformed argument"
    );
}

fn qpack_capacity(opts: serde_json::Value) -> u64 {
    qpack_max_table_capacity(&opts).expect("options should be accepted")
}

#[test]
fn parse_qpack_capacity_defaults_to_static_only() {
    assert_eq!(qpack_capacity(json!({})), 0);
    assert_eq!(qpack_capacity(json!({ "enableDynamicQpack": false })), 0);
}

#[test]
fn parse_qpack_capacity_preset_expands_to_4096() {
    assert_eq!(qpack_capacity(json!({ "enableDynamicQpack": true })), 4096);
}

#[test]
fn parse_qpack_capacity_explicit_wins_over_preset() {
    // Explicit capacity beats the boolean preset in both directions.
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": 1024, "enableDynamicQpack": true })),
        1024
    );
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": 0, "enableDynamicQpack": true })),
        0
    );
}

#[test]
fn parse_qpack_capacity_clamps_to_max() {
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": 1_000_000 })),
        65536
    );
}

/// A capacity that is present but unusable is rejected, rather than falling
/// through to a preset the caller never asked for.
#[test]
fn parse_qpack_capacity_rejects_a_value_that_is_not_a_count() {
    for value in [json!(-1), json!(1.5), json!("4096"), json!(true), json!([])] {
        let error = qpack_max_table_capacity(
            &json!({ "qpackMaxTableCapacity": value, "enableDynamicQpack": true }),
        )
        .expect_err("a non-integer capacity should be rejected")
        .to_string();

        assert!(
            error.starts_with("E_INVALID_ARGUMENT: qpackMaxTableCapacity"),
            "unexpected error: {error}"
        );
    }

    // An explicit null is absence, not a malformed value.
    assert_eq!(
        qpack_capacity(json!({ "qpackMaxTableCapacity": null, "enableDynamicQpack": true })),
        4096
    );
}

//! How a client options object's trust inputs parse, and the codes their
//! refusals carry for a caller of the addon that skips the facade.

use super::{ClientTrust, parse_client_trust};
use serde_json::json;

fn pins(entries: serde_json::Value) -> serde_json::Value {
    json!({ "serverCertificateHashes": entries })
}

#[test]
fn a_sha_256_pin_of_32_bytes_is_read_as_given() {
    let digest: Vec<u8> = (0..32).collect();
    let trust = parse_client_trust(&pins(json!([{ "algorithm": "sha-256", "value": digest }])))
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
        let error = match parse_client_trust(&pins(entries)) {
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
        let error = parse_client_trust(&pins(value)).expect_err("a malformed list was accepted");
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
        let error = parse_client_trust(&opts).expect_err("a malformed option was accepted");
        assert_eq!(error.to_string(), format!("E_INVALID_ARGUMENT: {expected}"));
    }
}

/// `connect` refuses these before it dials.
#[tokio::test]
async fn a_direct_connect_refuses_options_of_the_wrong_type() {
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
    for (mut opts, expected) in cases {
        opts["limits"] = json!({ "handshakeTimeoutMs": 100 });
        let client = super::parse_client_limits(&opts).expect("valid limits");
        let error = match super::run_connect("https://127.0.0.1:9/", opts, client).await {
            Ok(_) => panic!("{expected}: connected"),
            Err(error) => error,
        };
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
        let trust = parse_client_trust(&opts).expect("a single trust input is accepted");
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
        let error = match parse_client_trust(&opts) {
            Ok(trust) => panic!("{opts}: mixed trust was accepted as {trust:?}"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), expected, "{opts}");
    }
}

/// A direct addon connect with mixed trust is refused before anything is
/// dialled, and a 0-RTT vault refuses it as well. A short handshake bound
/// makes a connect that wrongly dials fail fast with another code.
#[tokio::test]
async fn a_direct_connect_and_the_vault_refuse_mixed_trust() {
    let opts = json!({
        "tls": { "insecureSkipVerify": true },
        "serverCertificateHashes": [{ "algorithm": "sha-256", "value": vec![7u8; 32] }],
        "limits": { "handshakeTimeoutMs": 100 },
    });
    let expected = "E_INVALID_ARGUMENT: serverCertificateHashes and tls.insecureSkipVerify are mutually exclusive";
    let client = super::parse_client_limits(&opts).expect("valid limits");
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        super::run_connect("https://127.0.0.1:1/", opts.clone(), client),
    )
    .await
    .map(|connect| connect.map(drop).map_err(|e| e.to_string()));
    assert!(
        matches!(&outcome, Ok(Err(reason)) if reason == expected),
        "a connect with mixed trust must be refused, got {outcome:?}"
    );
    let vault = crate::zero_rtt::export_zero_rtt_vault(opts.to_string(), None)
        .expect_err("the vault refuses mixed trust");
    assert_eq!(vault.reason, expected);
}

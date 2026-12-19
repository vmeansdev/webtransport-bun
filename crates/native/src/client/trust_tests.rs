//! How a client options object's trust inputs parse, and the codes their
//! refusals carry for a caller of the addon that skips the facade.

use super::parse_client_trust;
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
    assert_eq!(trust.pinned_hashes, vec![expected]);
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

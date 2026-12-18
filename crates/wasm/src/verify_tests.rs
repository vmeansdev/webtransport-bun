use std::time::Duration;

use base64::Engine as _;
use rustls::client::danger::ServerCertVerifier as _;
use sha2::{Digest, Sha256};

use super::PinnedCertVerifier;

const VALID_P256: &str = "MIIBfzCCASWgAwIBAgIUXwpn6fOSji32DFHnVw7Sky3+hrowCgYIKoZIzj0EAwIwFTETMBEGA1UEAwwKdmFsaWQtcDI1NjAeFw0yNjA3MjIwNTM5NTRaFw0yNjA4MDUwNTM5NTRaMBUxEzARBgNVBAMMCnZhbGlkLXAyNTYwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAStLKs6zsvjy6KjYyPzc8IR97TPh1KxwrVRh2lYt8bk4YAFgZfQjcjB5tIi7AU0RuNerC8sQhhSU44E4WL9GvFSo1MwUTAdBgNVHQ4EFgQUxEkHWuKQ+toG6v+o5bZsQiTkaKQwHwYDVR0jBBgwFoAUxEkHWuKQ+toG6v+o5bZsQiTkaKQwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNIADBFAiEA58sCbUYcoBES7NUQq8FlBfXdNB0VLOTk138F4sWX/IICIHxdR+Fu75jRLDe8P80KcuKAgbUA7lA9u0QfYsfffAhq";
const LONG_P256: &str = "MIIBfjCCASOgAwIBAgIUYq2K9L2ri/TM279Cs/kFIgDhmr8wCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJbG9uZy1wMjU2MB4XDTI2MDcyMjA1Mzk1NFoXDTI2MDgwNjA1Mzk1NFowFDESMBAGA1UEAwwJbG9uZy1wMjU2MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEBrllLTbdGhpvhNiMgYzcKt5xX+Nqeyu9NGH7WNXdWBv0GqjwTe1ZR5InfFj387Wuc4dQFfcj3eF2e7vLXFfpdqNTMFEwHQYDVR0OBBYEFC6osiqWTugtiZBXm4Lm3+uey2zAMB8GA1UdIwQYMBaAFC6osiqWTugtiZBXm4Lm3+uey2zAMA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSQAwRgIhAJsxD5Quwbvd8ics+jVhFNRlh+yQDBT7gs5zImVCkHZQAiEAq33qzZuKwl6MIdDtOC8XF2Ff+b0SED2sy4zEYD4dgks=";
const P384: &str = "MIIBsDCCATagAwIBAgIUGTBQU3N77JyAdKTC3VpK2yAabWkwCgYIKoZIzj0EAwIwDzENMAsGA1UEAwwEcDM4NDAeFw0yNjA3MjIwNTM5NTRaFw0yNjA4MDUwNTM5NTRaMA8xDTALBgNVBAMMBHAzODQwdjAQBgcqhkjOPQIBBgUrgQQAIgNiAASpdNjQtC50U0/cnb/QyyfNLAYDtDmfFxSsnAmUN8Sf/iKkGL4E3NavXqSQbQueWpbLjqX0oIbqalzT7TIdn2CPPYjfPNWXw3LKVQTi6QRoU75oL+vNyDXHlJiJjRu9al+jUzBRMB0GA1UdDgQWBBTOVU2dMZKryDSEMjFv8lxAC7pMzDAfBgNVHSMEGDAWgBTOVU2dMZKryDSEMjFv8lxAC7pMzDAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA2gAMGUCMCji2YB74VeHUveVaXkOhmcJ8yZUABXOdwZ5M55uPmrjRLaTPXbt73Vv3ALv48HdngIxANvn4DqfYSBc5u/W9UOGzsMcISoNkjDZU+qLSz2jJzYqFH9qehQZPL3ivXB5srH4LQ==";
const RSA: &str = "MIIC/TCCAeWgAwIBAgIUasJcTmf7Pvmkf8+FX+HX3qSNWsMwDQYJKoZIhvcNAQELBQAwDjEMMAoGA1UEAwwDcnNhMB4XDTI2MDcyMjA1Mzk1NFoXDTI2MDgwNTA1Mzk1NFowDjEMMAoGA1UEAwwDcnNhMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAlwQKsvnOHgMKWdN6HE4rUK/udv6LUC4Pm4e1uEj+VVe0q1tCRTa5KLr4VmPFTLtxnykpuEFxTvCCFHAY0yJY1oUuxVfxHEjGFu0vnxKIujJsTXEMH0WA4BC/aGUL3DY1GF0LHhd5uMEiKl+8GH40z23rZ5X1JN/uNj5y6JGeQKvVnYc8NkfYwF0tLEkBGwUvy5SCu50kEVWIjW71BtKCuwlpuzMizDTxyauCY1L7HStRKhdhKxIgVsNzC9etAlyK0YhWbYgYF5O7g41llQ5kYmBw623a0bHcstKqHVcNl+iIWhoJ4PEzDtWN3BktEUSVPk5I6Bh3paFVpT5xqvdNswIDAQABo1MwUTAdBgNVHQ4EFgQUnvq1ywpJJWTNoVcvjXurW/X5k0YwHwYDVR0jBBgwFoAUnvq1ywpJJWTNoVcvjXurW/X5k0YwDwYDVR0TAQH/BAUwAwEB/zANBgkqhkiG9w0BAQsFAAOCAQEAJCyNQxLD+EHqb8O4JdQQUmWkSzsbatU+qXyndnqZE0vs83odIeH19QDWmvUWvHqtv/+ra+HLhyiHvZb5FtY7uhQ8Osi/8NTB9vHUZ3Iwt5+Rhwm8u3BJurHk+eAIKCGQmG/oI/s69TSQd6RwecOrAr5U+yU1cjVWFBAij0TOVXGWbMnx/lL+4sduSVcnZbNEabT3lKA0iA5iq86hcuhZTiRs20IlmAdHvC6jaWntxyPXcsX9BT1y+8pJdWbIhH0owpn03qOFWPN+sLUBo4n1Y+DjTDicDK4RJyef93MVfD53BTlioyEfBsuMM0jftO0hPwIgHpxsrPK9eKENgJgwrA==";
const P256_SHA384: &str = "MIIBgTCCASegAwIBAgIUUKRj4mC7WU3KzPy/h85sSsA74zEwCgYIKoZIzj0EAwMwFjEUMBIGA1UEAwwLcDI1Ni1zaGEzODQwHhcNMjYwNzIyMDU0MDE5WhcNMjYwODA1MDU0MDE5WjAWMRQwEgYDVQQDDAtwMjU2LXNoYTM4NDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABMbHDgNodow816TwxKOavSAAMGeFkV/WEXpZt22TNR5nKfc1bJ+siCqspFdbHfbBzxHaRQqHOfzjgTnPv9n/EfCjUzBRMB0GA1UdDgQWBBR65S4zSUu19npsOi386HKh70yH1zAfBgNVHSMEGDAWgBR65S4zSUu19npsOi386HKh70yH1zAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMDA0gAMEUCIQDja4ysVBu6oRFxKw5DyOlf9AAGHjJEd0bIa2KOz5GM7wIgchRbCtIIx56yJQLVCcY7+p2y6F6SzWHnDroiKUsGEXU=";

fn fixture(encoded: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("fixed fixture is valid base64")
}

fn validity(der: &[u8]) -> (u64, u64) {
    let (remaining, cert) =
        x509_parser::parse_x509_certificate(der).expect("fixed fixture is valid DER");
    assert!(remaining.is_empty());
    (
        cert.validity().not_before.timestamp() as u64,
        cert.validity().not_after.timestamp() as u64,
    )
}

fn verify_with_matching_pin(der: &[u8], now: u64) -> Result<(), rustls::Error> {
    let digest: [u8; 32] = Sha256::digest(der).into();
    verify_with_pins(der, now, vec![digest])
}

fn verify_with_pins(der: &[u8], now: u64, pins: Vec<[u8; 32]>) -> Result<(), rustls::Error> {
    let verifier = PinnedCertVerifier::new(pins);
    let cert = rustls::pki_types::CertificateDer::from(der);
    let server_name =
        rustls::pki_types::ServerName::try_from("localhost").expect("static server name");
    verifier
        .verify_server_cert(
            &cert,
            &[],
            &server_name,
            &[],
            rustls::pki_types::UnixTime::since_unix_epoch(Duration::from_secs(now)),
        )
        .map(|_| ())
}

fn assert_application_verification_failure(result: Result<(), rustls::Error>) {
    assert!(matches!(
        result,
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::ApplicationVerificationFailure
        ))
    ));
}

fn mutate_sequence(der: &mut [u8], needle: &[u8], offset: usize, value: u8) {
    let index = der
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("fixture contains mutation target");
    der[index + offset] = value;
}

#[test]
fn verify_server_cert_valid_p256_pin_should_pass() {
    let der = fixture(VALID_P256);
    let (not_before, not_after) = validity(&der);
    verify_with_matching_pin(&der, not_before + (not_after - not_before) / 2)
        .expect("valid pinned certificate");
    verify_with_matching_pin(&der, not_before).expect("inclusive start");
    verify_with_matching_pin(&der, not_after).expect("inclusive end");
    let digest: [u8; 32] = Sha256::digest(&der).into();
    let mut other = digest;
    other[31] ^= 1;
    assert_application_verification_failure(verify_with_pins(&der, not_before, vec![other]));
    verify_with_pins(&der, not_before, vec![other, digest]).expect("second pin matches");
}

#[test]
fn parse_hashes_invalid_input_should_return_stable_tls_error() {
    const EXPECTED: &str = "E_TLS: invalid server certificate hash";
    let wrong_length = base64::engine::general_purpose::STANDARD.encode([0_u8; 31]);

    for input in ["", ",", "not-base64", wrong_length.as_str()] {
        assert_eq!(
            PinnedCertVerifier::parse_hashes(input).expect_err("invalid hash must fail"),
            EXPECTED
        );
    }
}

#[test]
fn verify_server_cert_invalid_metadata_with_matching_pin_should_fail_closed() {
    let valid = fixture(VALID_P256);
    let (not_before, not_after) = validity(&valid);
    assert_application_verification_failure(verify_with_matching_pin(&valid, not_before - 1));
    assert_application_verification_failure(verify_with_matching_pin(&valid, not_after + 1));

    for encoded in [LONG_P256, P384, RSA, P256_SHA384] {
        let der = fixture(encoded);
        let (fixture_start, fixture_end) = validity(&der);
        assert_application_verification_failure(verify_with_matching_pin(
            &der,
            fixture_start + (fixture_end - fixture_start) / 2,
        ));
    }

    let mut v1 = valid.clone();
    mutate_sequence(&mut v1, &[0xa0, 0x03, 0x02, 0x01, 0x02], 4, 0x00);
    assert_application_verification_failure(verify_with_matching_pin(&v1, not_before));

    let mut malformed_oid = valid.clone();
    mutate_sequence(
        &mut malformed_oid,
        &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        1,
        0xff,
    );
    assert_application_verification_failure(verify_with_matching_pin(&malformed_oid, not_before));

    let mut malformed_time = valid.clone();
    mutate_sequence(&mut malformed_time, &[0x17, 0x0d], 2, b'X');
    assert_application_verification_failure(verify_with_matching_pin(&malformed_time, not_before));

    let mut trailing_data = valid;
    trailing_data.push(0);
    assert_application_verification_failure(verify_with_matching_pin(&trailing_data, not_before));

    assert_application_verification_failure(verify_with_matching_pin(
        &[0x30, 0x82, 0xff, 0xff],
        not_before,
    ));
}

#[test]
fn verify_server_cert_deterministic_malformed_der_corpus_should_never_panic_or_accept() {
    let mut state = 0x9e37_79b9_u32;
    for case in 0..10_000_u32 {
        let len = 4 + (case as usize % 509);
        let mut der = vec![0_u8; len];
        der[0] = 0x30;
        der[1] = 0x82;
        der[2] = 0xff;
        der[3] = 0xff;
        for byte in &mut der[4..] {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }
        assert_application_verification_failure(verify_with_matching_pin(&der, 0));
    }
}

#[test]
fn certificate_satisfies_pin_policy_at_mirrors_unix_time_helper() {
    let der = fixture(VALID_P256);
    let (not_before, not_after) = validity(&der);
    let mid = not_before + (not_after - not_before) / 2;
    assert!(super::certificate_satisfies_pin_policy_at(&der, mid));
    assert!(!super::certificate_satisfies_pin_policy_at(
        &der,
        not_before.saturating_sub(1)
    ));
    // Seconds that cannot fit in i64 must fail closed (fuzz/host clock safety).
    assert!(!super::certificate_satisfies_pin_policy_at(&der, u64::MAX));
}

#[test]
fn parse_hashes_accepts_csv_and_client_crypto_builds() {
    let der = fixture(VALID_P256);
    let digest: [u8; 32] = Sha256::digest(&der).into();
    let encoded = base64::engine::general_purpose::STANDARD.encode(digest);
    let hashes =
        PinnedCertVerifier::parse_hashes(&format!(" ,{encoded}, ")).expect("trimmed valid hash");
    assert_eq!(hashes, vec![digest]);
    let second = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
    assert_eq!(
        PinnedCertVerifier::parse_hashes(&format!("{encoded}, {second}")).unwrap(),
        vec![digest, [1; 32]]
    );

    let cfg = super::client_crypto_pinned(hashes).expect("pinned client crypto");
    assert_eq!(cfg.alpn_protocols, vec![b"h3".to_vec()]);

    let verifier = PinnedCertVerifier::new(vec![digest]);
    assert_eq!(
        verifier.supported_verify_schemes(),
        vec![rustls::SignatureScheme::ECDSA_NISTP256_SHA256]
    );
}

#[test]
fn ca_roots_client_crypto_builds_from_a_pem_bundle() {
    let ca = crate::cert::generate("ca.example", 14, 1_700_000_000).expect("ca cert");
    let cfg = super::client_crypto_ca_roots(&ca.cert_pem).expect("ca client crypto");
    assert_eq!(cfg.alpn_protocols, vec![b"h3".to_vec()]);

    // Multiple anchors in one bundle are all installed.
    let second = crate::cert::generate("ca2.example", 14, 1_700_000_000).expect("ca2 cert");
    let bundle = format!("{}\n{}", ca.cert_pem, second.cert_pem);
    super::client_crypto_ca_roots(&bundle).expect("multi-anchor bundle");

    // The trust dispatcher routes to the same builders.
    super::client_crypto(super::ClientTrust::CaRoots(ca.cert_pem.clone()))
        .expect("dispatched ca crypto");
    let digest: [u8; 32] = Sha256::digest(fixture(VALID_P256)).into();
    super::client_crypto(super::ClientTrust::Pinned(vec![digest]))
        .expect("dispatched pinned crypto");
}

#[test]
fn ca_roots_verifier_accepts_a_leaf_issued_by_the_trusted_anchor_only() {
    let now_unix = 1_700_000_000;
    let chain = crate::cert::generate_ca_signed("localhost", 14, now_unix).expect("chain");
    let other =
        crate::cert::generate_ca_signed("other.example", 14, now_unix).expect("other chain");

    let verify_against = |ca_pem: &str| {
        let verifier = super::ca_roots_verifier(
            ca_pem,
            std::sync::Arc::new(rustls::crypto::ring::default_provider()),
        )
        .expect("ca verifier");
        let leaf = rustls::pki_types::CertificateDer::from(chain.leaf.cert_der.clone());
        let server_name =
            rustls::pki_types::ServerName::try_from("localhost").expect("static server name");
        verifier
            .verify_server_cert(
                &leaf,
                &[],
                &server_name,
                &[],
                rustls::pki_types::UnixTime::since_unix_epoch(Duration::from_secs(
                    now_unix as u64 + 3600,
                )),
            )
            .map(|_| ())
    };

    verify_against(&chain.ca_pem).expect("leaf must verify against its own CA");
    verify_against(&format!("{}\n{}", chain.ca_pem, other.ca_pem)).expect("trusted first anchor");
    verify_against(&format!("{}\n{}", other.ca_pem, chain.ca_pem)).expect("trusted second anchor");
    let rejected = verify_against(&other.ca_pem).expect_err("foreign CA must not verify");
    assert!(
        matches!(
            rejected,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
        ),
        "unexpected rejection: {rejected}"
    );
}

#[test]
fn client_trust_from_config_picks_pinning_or_ca_roots() {
    use super::ClientTrust;

    let digest: [u8; 32] = Sha256::digest(fixture(VALID_P256)).into();
    let encoded = base64::engine::general_purpose::STANDARD.encode(digest);

    assert_eq!(
        ClientTrust::from_config(&serde_json::json!({ "certHashesBase64": encoded }))
            .expect("pinned trust"),
        ClientTrust::Pinned(vec![digest])
    );
    assert_eq!(
        ClientTrust::from_config(&serde_json::json!({ "caPem": "roots" })).expect("ca trust"),
        ClientTrust::CaRoots("roots".to_string())
    );

    // Blank strings count as absent, so an unset option is not mistaken
    // for an empty trust set.
    assert_eq!(
        ClientTrust::from_config(
            &serde_json::json!({ "certHashesBase64": encoded, "caPem": "  " })
        )
        .expect("blank caPem ignored"),
        ClientTrust::Pinned(vec![digest])
    );

    let err = ClientTrust::from_config(
        &serde_json::json!({ "certHashesBase64": encoded, "caPem": "roots" }),
    )
    .expect_err("both trust models supplied");
    assert!(
        err.starts_with("E_INVALID_ARGUMENT"),
        "unexpected error: {err}"
    );
    assert!(err.contains("mutually exclusive"));

    let err =
        ClientTrust::from_config(&serde_json::json!({})).expect_err("no trust model supplied");
    assert_eq!(err, "E_TLS: certHashesBase64 missing");

    // A malformed pin still maps to the pin-specific E_TLS error.
    let err = ClientTrust::from_config(&serde_json::json!({ "certHashesBase64": "!!" }))
        .expect_err("malformed pin");
    assert!(err.starts_with("E_TLS"), "unexpected error: {err}");
}

#[test]
fn ca_roots_reject_malformed_bundles_with_stable_tls_errors() {
    // Every rejection must map to E_TLS, matching how native reports a bad
    // caPem — never a generic internal error.
    for bad in [
        "",
        "   ",
        "not a pem at all",
        "-----BEGIN CERTIFICATE-----\nZm9v\n-----END CERTIFICATE-----",
    ] {
        let err = super::client_crypto_ca_roots(bad).expect_err("malformed caPem must be rejected");
        assert!(
            err.starts_with("E_TLS"),
            "unexpected error for {bad:?}: {err}"
        );
    }

    // A PEM carrying a private key rather than a certificate is not a root.
    let generated = crate::cert::generate("key.example", 14, 1_700_000_000).expect("cert");
    let err = super::client_crypto_ca_roots(&generated.key_pem).expect_err("key pem is not a root");
    assert!(err.starts_with("E_TLS"), "unexpected error: {err}");
}

#[test]
fn verify_tls_signatures_reject_non_p256_schemes() {
    assert!(matches!(
        super::ensure_p256_signature_scheme(rustls::SignatureScheme::RSA_PKCS1_SHA256),
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::ApplicationVerificationFailure
        ))
    ));
    assert!(
        super::ensure_p256_signature_scheme(rustls::SignatureScheme::ECDSA_NISTP256_SHA256).is_ok()
    );
    assert_eq!(super::format_verify_error("x"), "x");
}

/// A PEM block whose body is not decodable is a parse failure, not an
/// empty-but-valid anchor list.
#[test]
fn ca_roots_verifier_rejects_a_pem_block_with_a_corrupt_body() {
    let corrupt = "-----BEGIN CERTIFICATE-----\n!!!not base64!!!\n-----END CERTIFICATE-----\n";
    let err = super::ca_roots_verifier(
        corrupt,
        std::sync::Arc::new(rustls::crypto::ring::default_provider()),
    )
    .expect_err("a corrupt PEM body must not build a root store");
    assert!(err.starts_with("E_TLS: caPem:"), "unexpected error: {err}");
}

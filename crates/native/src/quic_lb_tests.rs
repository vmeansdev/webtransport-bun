use super::*;
use std::collections::HashSet;

fn config() -> QuicLbConfig {
    QuicLbConfig::new(vec![0xAB, 0xCD], 8, 3).expect("valid config")
}

#[test]
fn server_id_must_be_at_least_one_octet() {
    assert_eq!(
        QuicLbConfig::new(Vec::new(), 8, 0),
        Err(QuicLbConfigError::ServerIdTooShort)
    );
    assert!(QuicLbConfig::new(vec![7], 4, 0).is_ok());
}

#[test]
fn nonce_must_be_at_least_four_octets() {
    assert_eq!(
        QuicLbConfig::new(vec![1], 3, 0),
        Err(QuicLbConfigError::NonceTooShort(3))
    );
    assert!(QuicLbConfig::new(vec![1], 4, 0).is_ok());
}

#[test]
fn server_id_and_nonce_must_sum_to_nineteen_or_less() {
    assert!(QuicLbConfig::new(vec![0; 15], 4, 0).is_ok());
    assert_eq!(
        QuicLbConfig::new(vec![0; 16], 4, 0),
        Err(QuicLbConfigError::BlockTooLong(20))
    );
}

#[test]
fn config_rotation_rejects_the_reserved_codepoint_and_anything_wider() {
    assert_eq!(
        QuicLbConfig::new(vec![1], 4, 0b111),
        Err(QuicLbConfigError::ReservedConfigRotation)
    );
    assert_eq!(
        QuicLbConfig::new(vec![1], 4, 8),
        Err(QuicLbConfigError::ConfigRotationOutOfRange(8))
    );
    for rotation in 0..=6u8 {
        assert!(QuicLbConfig::new(vec![1], 4, rotation).is_ok());
    }
}

#[test]
fn cid_len_is_first_octet_plus_both_fields() {
    assert_eq!(config().cid_len(), 11);
    assert_eq!(QuicLbConfig::new(vec![1], 4, 0).unwrap().cid_len(), 6);
    assert_eq!(QuicLbConfig::new(vec![0; 15], 4, 0).unwrap().cid_len(), 20);
}

#[test]
fn generated_cids_carry_the_configured_rotation_and_server_id() {
    let cfg = config();
    let mut generator = QuicLbCidGenerator::new(cfg.clone());
    for _ in 0..64 {
        let cid = generator.generate_cid();
        let bytes: &[u8] = &cid;
        assert_eq!(bytes.len(), 11);
        assert_eq!(bytes[0] >> 5, 3);
        assert_eq!(&bytes[1..3], &[0xAB, 0xCD]);
        assert_eq!(decode_config_rotation(bytes), Some(3));
        assert_eq!(decode_server_id(bytes, 2), Some(&[0xAB, 0xCD][..]));
    }
}

#[test]
fn nonces_differ_across_many_generations() {
    let cfg = config();
    let mut generator = QuicLbCidGenerator::new(cfg.clone());
    let mut seen = HashSet::new();
    let mut low_bits = HashSet::new();
    let mut nonces = HashSet::new();
    for _ in 0..1000 {
        let cid = generator.generate_cid();
        let bytes: &[u8] = &cid;
        nonces.insert(bytes[3..].to_vec());
        low_bits.insert(bytes[0] & 0b0001_1111);
        assert!(
            seen.insert(bytes.to_vec()),
            "a repeated CID would spin quinn's new_cid uniqueness loop"
        );
    }
    assert_eq!(nonces.len(), 1000);
    // The five low bits are random, not a constant (§3.3). Seeing at least
    // half the codepoints in 1000 draws is overwhelming for a real CSPRNG.
    assert!(
        low_bits.len() >= 16,
        "first-octet low bits look constant: {} distinct values",
        low_bits.len()
    );
}

#[test]
fn validate_accepts_own_cids() {
    let mut generator = QuicLbCidGenerator::new(config());
    for _ in 0..64 {
        let cid = generator.generate_cid();
        assert!(generator.validate(&cid).is_ok());
    }
}

#[test]
fn validate_rejects_wrong_length_rotation_and_foreign_server_id() {
    let generator = QuicLbCidGenerator::new(config());

    let short = ConnectionId::new(&[0b0110_0000, 0xAB, 0xCD, 0, 0, 0, 0]);
    assert!(
        generator.validate(&short).is_err(),
        "wrong length must be junk"
    );

    let mut peer =
        QuicLbCidGenerator::new(QuicLbConfig::new(vec![0xAB, 0xCD], 8, 4).expect("other rotation"));
    let rotated = peer.generate_cid();
    assert!(
        generator.validate(&rotated).is_err(),
        "another configuration's CIDs must be junk"
    );

    let mut foreign =
        QuicLbCidGenerator::new(QuicLbConfig::new(vec![0x01, 0x02], 8, 3).expect("other id"));
    let elsewhere = foreign.generate_cid();
    assert!(
        generator.validate(&elsewhere).is_err(),
        "a sibling instance's CIDs must be junk here"
    );
    assert!(
        foreign.validate(&elsewhere).is_ok(),
        "but must be valid at the instance that issued them"
    );
}

#[test]
fn decode_helper_roundtrips_and_refuses_short_input() {
    let cfg = QuicLbConfig::new(vec![9, 8, 7], 4, 2).expect("config");
    let mut generator = QuicLbCidGenerator::new(cfg);
    let cid = generator.generate_cid();
    let bytes: &[u8] = &cid;
    assert_eq!(decode_server_id(bytes, 3), Some(&[9, 8, 7][..]));
    assert_eq!(decode_config_rotation(bytes), Some(2));

    assert_eq!(decode_server_id(&[0x40, 9, 8], 3), None);
    assert_eq!(decode_server_id(&[], 1), None);
    assert_eq!(decode_server_id(bytes, 0), None);
    assert_eq!(decode_server_id(bytes, usize::MAX), None);
    assert_eq!(decode_config_rotation(&[]), None);
}

#[test]
fn factory_builds_generators_that_agree_on_the_server_id() {
    let factory = QuicLbCidGenerator::factory(config());
    let mut first = factory();
    let second = factory();
    let cid = first.generate_cid();
    assert!(
        second.validate(&cid).is_ok(),
        "generators from one factory must recognize each other's CIDs"
    );
}

#[test]
fn cid_lifetime_is_none_so_quinn_does_not_time_out_cids() {
    assert_eq!(QuicLbCidGenerator::new(config()).cid_lifetime(), None);
}

#[test]
fn raw_quic_lb_parser_distinguishes_null_from_invalid_or_configured_options() {
    let omitted = parse_quic_lb_options(&serde_json::json!({})).expect("omitted option");
    assert!(omitted.is_none());
    let null = parse_quic_lb_options(&serde_json::json!({"quicLb":null})).expect("null option");
    assert!(null.is_none());
    assert!(
        matches!(parse_quic_lb_options(&serde_json::json!({"quicLb":false})),Err(message) if message.contains("quicLb"))
    );
    assert!(
        parse_quic_lb_options(&serde_json::json!({"quicLb":{"serverId":[1],"nonceLen":8}}))
            .expect("configured")
            .is_some()
    );
}

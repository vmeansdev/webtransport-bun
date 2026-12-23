//! How server TLS JSON parses, and the codes its refusals carry.

use super::*;

fn tls(json: &str) -> Result<ResolverConfig, TlsRefusal> {
    let config = tls_from_json(json)?;
    config.validate().map(|()| config)
}

#[test]
fn malformed_or_unsupported_tls_json_is_refused() {
    for refused in [
        tls("{not-json").unwrap_err(),
        tls_update_from_json("{not-json").err().expect("patch"),
        sni_certs_from_json("null").expect_err("SNI entries"),
        unknown_sni_policy("allow").expect_err("policy"),
        tls(r#"{"certPem":"C","keyPem":"K","unknownSniPolicy":"allow"}"#).unwrap_err(),
    ] {
        assert_eq!(refused.code, "E_INVALID_ARGUMENT", "{refused}");
    }
    let ca = r#"{"certPem":"C","keyPem":"K","caPem":"CA"}"#;
    assert_eq!(tls(ca).unwrap_err().code, "E_UNSUPPORTED_ARGUMENT");
    let patch = tls_update_from_json(ca).err().expect("patch caPem");
    assert_eq!(patch.code, "E_UNSUPPORTED_ARGUMENT");
}

#[test]
fn a_tls_patch_tells_omitted_fields_from_empty_ones() {
    let empty = tls_update_from_json("{}").expect("empty patch");
    assert!(empty.cert_pem.is_none() && empty.key_pem.is_none());
    assert!(empty.sni.is_none() && empty.sni_upsert.is_none() && empty.sni_remove.is_none());
    assert!(empty.unknown_sni_policy.is_none());
    let given = tls_update_from_json(
        r#"{"certPem":"C","keyPem":"K","sni":[],"sniRemove":["b.example"],
        "sniUpsert":[{"serverName":"c.example","certPem":"CC","keyPem":"CK"}],
        "unknownSniPolicy":"reject"}"#,
    )
    .expect("patch");
    assert_eq!(given.cert_pem.as_deref(), Some("C"));
    assert_eq!(given.key_pem.as_deref(), Some("K"));
    assert!(given.sni.expect("sni").is_empty());
    assert_eq!(given.sni_remove, Some(vec!["b.example".to_string()]));
    assert_eq!(
        given.sni_upsert.expect("upsert")[0].server_name,
        "c.example"
    );
    assert_eq!(given.unknown_sni_policy, Some(UnknownSniPolicy::Reject));
}

#[test]
fn unknown_sni_policy_reads_its_two_names_only() {
    assert_eq!(unknown_sni_policy("reject"), Ok(UnknownSniPolicy::Reject));
    assert_eq!(unknown_sni_policy("default"), Ok(UnknownSniPolicy::Default));
    let err = unknown_sni_policy("allow").unwrap_err();
    assert_eq!(err.code, "E_INVALID_ARGUMENT");
    assert!(err.detail.contains("unknownSniPolicy"));
    assert!(err.detail.contains("allow"));
}

#[test]
fn parse_tls_resolver_config_accepts_default_only_and_rejects_bad_shapes() {
    let ok =
        tls(r#"{"certPem":"CERT","keyPem":"KEY","sni":[],"unknownSniPolicy":"reject"}"#).unwrap();
    assert_eq!(ok.default_cert_pem, "CERT");
    assert_eq!(ok.default_key_pem, "KEY");
    assert!(ok.sni_certs.is_empty());
    assert!(matches!(
        ok.unknown_sni_policy,
        Some(UnknownSniPolicy::Reject)
    ));

    let with_sni = tls(
        r#"{"certPem":"CERT","keyPem":"KEY","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}],"unknownSniPolicy":"default"}"#,
    )
    .unwrap();
    assert_eq!(with_sni.sni_certs.len(), 1);
    assert_eq!(with_sni.sni_certs[0].cert_pem, "C2");
    assert_eq!(with_sni.sni_certs[0].key_pem, "K2");
    assert_eq!(with_sni.sni_certs[0].server_name, "a.example");
    assert!(matches!(
        with_sni.unknown_sni_policy,
        Some(UnknownSniPolicy::Default)
    ));

    let ca_err = tls(r#"{"certPem":"CERT","keyPem":"KEY","caPem":"CA","sni":[]}"#).unwrap_err();
    assert_eq!(ca_err.code, "E_UNSUPPORTED_ARGUMENT");
    assert!(ca_err.detail.contains("caPem is not supported"));

    let sni_without_default = tls(
        r#"{"certPem":"","keyPem":"","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}]}"#,
    )
    .unwrap_err();
    assert_eq!(sni_without_default.code, "E_INVALID_ARGUMENT");
    assert!(
        sni_without_default
            .detail
            .contains("require non-empty default certPem/keyPem")
    );

    let bad_json = tls("{not-json").unwrap_err();
    assert_eq!(bad_json.code, "E_INVALID_ARGUMENT");
    assert!(bad_json.detail.contains("invalid server tls JSON"));

    let empty_with_policy =
        tls(r#"{"certPem":"","keyPem":"","sni":[],"unknownSniPolicy":"reject"}"#).unwrap_err();
    assert_eq!(empty_with_policy.code, "E_INVALID_ARGUMENT");
    assert!(
        empty_with_policy
            .detail
            .contains("require non-empty default certPem/keyPem")
    );

    let empty_key_with_sni = tls(
        r#"{"certPem":"CERT","keyPem":"","sni":[{"serverName":"a.example","certPem":"C2","keyPem":"K2"}]}"#,
    )
    .unwrap_err();
    assert_eq!(empty_key_with_sni.code, "E_INVALID_ARGUMENT");
    assert!(
        empty_key_with_sni
            .detail
            .contains("require non-empty default certPem/keyPem")
    );
}

#[test]
fn parse_sni_entries_json_round_trips_entries() {
    let entries = sni_certs_from_json(
        r#"[{"serverName":"one.example","certPem":"C1","keyPem":"K1"},{"serverName":"two.example","certPem":"C2","keyPem":"K2"}]"#,
    )
    .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].server_name, "one.example");
    assert_eq!(entries[0].cert_pem, "C1");
    assert_eq!(entries[0].key_pem, "K1");
    assert_eq!(entries[1].server_name, "two.example");
    assert_eq!(entries[1].cert_pem, "C2");
    assert_eq!(entries[1].key_pem, "K2");

    let err = sni_certs_from_json("null").unwrap_err();
    assert_eq!(err.code, "E_INVALID_ARGUMENT");
    assert!(err.detail.contains("invalid server SNI JSON"));
}

#[test]
fn a_tls_patch_field_of_another_type_is_refused() {
    for patch in [
        r#"{"sni":"nope"}"#,
        r#"{"sniRemove":"a.example"}"#,
        r#"{"sniRemove":[1]}"#,
        r#"{"unknownSniPolicy":"allow"}"#,
    ] {
        let refused = tls_update_from_json(patch).err().expect("refusal");
        assert_eq!(refused.code, "E_INVALID_ARGUMENT", "{patch}");
    }
}

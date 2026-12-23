//! What a direct caller of the addon gets for options the facade refuses.

use super::*;

const TLS: &str = r#"{"certPem":"","keyPem":"","selfSigned":true}"#;

fn parse(options: &str, port: u32) -> WtResult<ServerConfig> {
    server_config(ServerArgs {
        host: "127.0.0.1",
        port,
        debug: false,
        options,
        limits: "{}",
        rate_limits: "{}",
        tls: TLS,
    })
}

fn refusal(server_opts: &str, port: u32) -> String {
    match parse(server_opts, port) {
        Ok(_) => panic!("accepted {server_opts} on port {port}"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn malformed_server_options_are_refused_not_defaulted() {
    let error = refusal("{not-json", 4433);
    assert!(
        error.starts_with("E_INVALID_ARGUMENT: invalid server options JSON:"),
        "{error}"
    );
    for not_an_object in ["null", "[]", "5"] {
        assert_eq!(
            refusal(not_an_object, 4433),
            "E_INVALID_ARGUMENT: server options must be an object"
        );
    }
}

#[test]
fn a_port_above_65535_is_refused_not_clamped() {
    for port in [65_536, u32::MAX] {
        assert_eq!(
            refusal("{}", port),
            format!("E_INVALID_ARGUMENT: port must be an integer from 0 to 65535, got {port}")
        );
    }
}

#[test]
fn a_server_boolean_of_another_type_is_refused() {
    for key in [
        "enable0Rtt",
        "allowEarlySession",
        "enableDynamicQpack",
        "reusePort",
    ] {
        for value in ["1", r#""true""#, "[]"] {
            assert_eq!(
                refusal(&format!(r#"{{"{key}":{value}}}"#), 4433),
                format!("E_INVALID_ARGUMENT: {key} must be a boolean")
            );
        }
    }
}

#[test]
fn an_egress_pacer_that_is_not_an_object_is_refused() {
    assert_eq!(
        refusal(r#"{"egressPacer":5}"#, 4433),
        "E_INVALID_ARGUMENT: egressPacer must be an object"
    );
}

#[test]
fn the_addon_refuses_an_early_session_without_0rtt_as_the_facade_does() {
    assert_eq!(
        refusal(r#"{"allowEarlySession":true}"#, 4433),
        "E_INVALID_ARGUMENT: allowEarlySession requires enable0Rtt: true"
    );
}

#[test]
fn steering_requires_both_reuse_port_and_quic_lb_during_native_parsing() {
    // Exercise only the native shape checks. No sockets or pinned maps are opened.
    assert_eq!(
        crate::reuseport_steering::steering_supported(),
        cfg!(target_os = "linux"),
        "steering capability must match the target OS"
    );
    let mut options = serde_json::json!({
        "reusePortSteering": {"sockArrayPinPath": "/fixture/socks", "key": 513, "attachProgPinPath": "/fixture/prog"},
        "quicLb": {"serverId": [2,1], "nonceLen":8}
    });
    if !cfg!(target_os = "linux") {
        // On non-Unix hosts even reusePort alone is unsupported. Avoid
        // masking the independent steering error with that earlier refusal.
        options["reusePort"] = serde_json::json!(cfg!(unix));
        let Err(unsupported) = parse(&options.to_string(), 4433) else {
            panic!("steering accepted outside Linux")
        };
        assert!(
            unsupported
                .to_string()
                .starts_with("E_UNSUPPORTED_ARGUMENT: reusePortSteering requires Linux")
        );
        return;
    }
    let Err(missing_reuse) = parse(&options.to_string(), 4433) else {
        panic!("steering without a socket group")
    };
    assert_eq!(
        missing_reuse.to_string(),
        "E_INVALID_ARGUMENT: reusePortSteering requires reusePort: true"
    );
    options["reusePort"] = serde_json::json!(true);
    let config = parse(&options.to_string(), 4433).expect("complete steering configuration");
    let PortSharing::ReusePort { steering } = config.sharing else {
        panic!("reusePort parsed as an exclusive bind")
    };
    let lb = config.quic_lb.expect("configured QUIC-LB");
    assert_eq!(lb.server_id(), &[2, 1]);
    assert_eq!(lb.nonce_len(), 8);
    let steering = steering.expect("configured steering");
    assert_eq!(steering.key, 513);
    assert_eq!(steering.sock_array_pin_path, "/fixture/socks");
    assert_eq!(
        steering.attach_prog_pin_path.as_deref(),
        Some("/fixture/prog")
    );
    options.as_object_mut().unwrap().remove("quicLb");
    let Err(missing_lb) = parse(&options.to_string(), 4433) else {
        panic!("steering without a connection ID")
    };
    assert!(
        missing_lb
            .to_string()
            .starts_with("E_INVALID_ARGUMENT: reusePortSteering requires quicLb")
    );
}

fn parse_steering(json: &str) -> Result<Option<ReusePortSteering>, String> {
    steering(&serde_json::from_str(json).expect("test json")).map_err(|error| error.to_string())
}

#[test]
fn absent_steering_parses_to_none() {
    assert_eq!(parse_steering("{}"), Ok(None));
}

#[test]
fn full_steering_option_parses() {
    let parsed = parse_steering(
        r#"{"reusePortSteering": {"sockArrayPinPath": "/sys/fs/bpf/g6/socks",
            "key": 3, "attachProgPinPath": "/sys/fs/bpf/g6/steer"}}"#,
    )
    .expect("valid option")
    .expect("present");
    assert_eq!(parsed.key, 3);
    assert_eq!(parsed.sock_array_pin_path, "/sys/fs/bpf/g6/socks");
    assert_eq!(
        parsed.attach_prog_pin_path.as_deref(),
        Some("/sys/fs/bpf/g6/steer")
    );
}

#[test]
fn steering_shape_errors_are_specific() {
    assert!(
        parse_steering(r#"{"reusePortSteering": 7}"#)
            .unwrap_err()
            .contains("must be an object")
    );
    assert!(
        parse_steering(r#"{"reusePortSteering": {"key": 0}}"#)
            .unwrap_err()
            .contains("sockArrayPinPath"),
        "missing map pin must be named"
    );
    assert!(
        parse_steering(r#"{"reusePortSteering": {"sockArrayPinPath": "/p", "key": -1}}"#)
            .unwrap_err()
            .contains("non-negative")
    );
    assert!(
        parse_steering(
            r#"{"reusePortSteering": {"sockArrayPinPath": "/p", "key": 0, "extra": 1}}"#
        )
        .unwrap_err()
        .contains("unknown field 'extra'")
    );
}

#[test]
fn raw_quic_lb_parser_distinguishes_null_from_invalid_or_configured_options() {
    let omitted = quic_lb(&serde_json::json!({})).expect("omitted option");
    assert!(omitted.is_none());
    let null = quic_lb(&serde_json::json!({"quicLb":null})).expect("null option");
    assert!(null.is_none());
    assert!(
        matches!(quic_lb(&serde_json::json!({"quicLb":false})),Err(error) if error.to_string().contains("quicLb"))
    );
    assert!(
        quic_lb(&serde_json::json!({"quicLb":{"serverId":[1],"nonceLen":8}}))
            .expect("configured")
            .is_some()
    );
}

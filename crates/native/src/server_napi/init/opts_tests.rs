//! What a direct caller of the addon gets for options the facade refuses.

use super::parse_server_opts;

fn refusal(server_opts: &str, port: u32) -> String {
    match parse_server_opts(server_opts, "{}", "{}", false, port) {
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

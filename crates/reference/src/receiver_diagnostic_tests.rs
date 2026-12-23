use super::*;

#[test]
fn paired_options_reject_invalid_descriptors_tokens_and_endpoint_counts() {
    let token = "a".repeat(64);
    assert!(valid_options(None, None, 512).is_ok());
    assert!(valid_options(Some(3), Some(&token), 128).is_ok());
    for (fd, value, count) in [
        (Some(3), None, 1),
        (None, Some(token.as_str()), 1),
        (Some(2), Some(token.as_str()), 1),
        (Some(-1), Some(token.as_str()), 1),
        (Some(3), Some("ABC"), 1),
        (Some(3), Some(token.as_str()), 0),
        (Some(3), Some(token.as_str()), 129),
    ] {
        assert!(
            valid_options(fd, value, count).is_err(),
            "accepted {fd:?}/{value:?}/{count}"
        );
    }
    assert!(valid_options(Some(3), Some(&"A".repeat(64)), 1).is_err());
    assert!(valid_options(Some(3), Some(&"g".repeat(64)), 1).is_err());
}

#[test]
fn option_duplicates_and_missing_values_fail() {
    let mut config = Config::default();
    assert!(config.set_fd(None).is_err());
    assert!(config.set_fd(Some("bad".into())).is_err());
    config.set_fd(Some("3".into())).unwrap();
    assert!(config.set_fd(Some("4".into())).is_err());
    assert!(config.set_token(None).is_err());
    config.set_token(Some("a".repeat(64))).unwrap();
    assert!(config.set_token(Some("b".repeat(64))).is_err());
    config.validate(128).unwrap();
}

#[test]
fn ready_bytes_map_bounds_and_duplicate_rejection() {
    let mut p = Protocol::new("a".repeat(64), false);
    let addresses = [
        "0.0.0.0:30000".parse().unwrap(),
        "[::1]:30001".parse().unwrap(),
    ];
    assert_eq!(
        p.ready(&addresses, 17, 20).unwrap(),
        format!(
            "G6RD1\tREADY\t{}\t17\t20\t2\n0\t0.0.0.0:30000\n1\t[::1]:30001\n",
            "a".repeat(64)
        )
        .as_bytes()
    );
    assert!(p.ready(&addresses, 17, 20).is_err());
    for addresses in [
        vec![],
        vec![addresses[0]; 2],
        (30000..30129)
            .map(|port| SocketAddr::from(([127, 0, 0, 1], port)))
            .collect(),
        vec!["0.0.0.0:0".parse().unwrap()],
    ] {
        assert!(
            Protocol::new("a".repeat(64), false)
                .ready(&addresses, 17, 20)
                .is_err()
        );
    }
    let large: Vec<SocketAddr> = (30000..30128)
        .map(|port| {
            format!("[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff%4294967295]:{port}")
                .parse()
                .unwrap()
        })
        .collect();
    assert!(
        Protocol::new("a".repeat(64), false)
            .ready(&large, u32::MAX, u64::MAX)
            .unwrap()
            .len()
            <= 16_378
    );
}

#[test]
fn phase_order_clocks_end_and_output_budgets() {
    for storm in [false, true] {
        let mut p = Protocol::new("a".repeat(64), storm);
        assert!(p.phase("connect", 1, 2).is_err());
        p.ready(&["0.0.0.0:30000".parse().unwrap()], 1, 10).unwrap();
        assert!(p.end(11).is_err());
        assert!(p.phase("steady", 11, 12).is_err());
        assert!(p.phase("connect", 9, 12).is_err());
        assert!(p.phase("connect", 11, 10).is_err());
        let phases: &[&str] = if storm {
            &[
                "connect",
                "steady",
                "drain",
                "storm",
                "post-storm",
                "idle",
                "stop",
            ]
        } else {
            &["connect", "steady", "drain", "idle", "stop"]
        };
        for (i, name) in phases.iter().enumerate() {
            let ns = 20 + i as u64 * 2;
            let frame = p.phase(name, ns, ns + 1).unwrap();
            assert_eq!(
                frame,
                format!(
                    "G6RD1\tPHASE\t{}\t{}\t{name}\t{ns}\t{}\n",
                    "a".repeat(64),
                    i + 1,
                    ns + 1
                )
                .as_bytes()
            );
        }
        // The schedule is exhausted before END. A duplicate stop has
        // valid clocks and room in both output budgets, even in storm mode.
        let consumed = (p.state, p.frames, p.bytes, p.last_ns);
        assert!(p.phase("stop", 90, 91).is_err());
        assert_eq!((p.state, p.frames, p.bytes, p.last_ns), consumed);
        assert!(p.end(12).is_err());
        assert_eq!(
            p.end(100).unwrap(),
            format!(
                "G6RD1\tEND\t{}\t{}\t100\n",
                "a".repeat(64),
                phases.len() + 1
            )
            .as_bytes()
        );
        assert!(p.end(101).is_err());
        assert_eq!(p.state, State::Ended);
        // END is only reachable after every phase. This rejection has
        // two valid reasons by construction, never an independent END guard.
        let terminal = (p.state, p.frames, p.bytes, p.last_ns);
        assert!(p.phase("stop", 101, 102).is_err());
        assert_eq!((p.state, p.frames, p.bytes, p.last_ns), terminal);
        assert_eq!(p.frames, phases.len() + 2);
        assert!(p.bytes <= 32_768);
    }
    let mut p = Protocol::new("a".repeat(64), false);
    assert!(p.bounded("x".repeat(513), 512).is_err());
    assert_eq!(MAX_READY, 16_378);
    p.frames = 9;
    p.bounded("x".into(), 512).unwrap();
    assert!(p.bounded("x".into(), 512).is_err());
    p.frames = 0;
    p.bytes = 32_767;
    p.bounded("x".into(), 512).unwrap();
    assert!(p.bounded("x".into(), 512).is_err());
}

#[tokio::test]
async fn disabled_runs_closure_even_without_subscribers_or_protocol_order() {
    let mut diagnostic = Diagnostic::open(&Config::default(), false).unwrap();
    diagnostic.start(&[]).await.unwrap();
    let (tx, rx) = tokio::sync::watch::channel(0);
    drop(rx);
    assert!(
        diagnostic
            .boundary("arbitrary", || tx.send(1))
            .unwrap()
            .is_err()
    );
    assert_eq!(diagnostic.boundary("stop", || 7).unwrap(), 7);
    diagnostic.end().unwrap();
}

#[cfg(not(target_os = "linux"))]
#[test]
fn enabled_mode_is_explicitly_rejected_off_linux() {
    let mut config = Config::default();
    config.set_fd(Some("3".into())).unwrap();
    config.set_token(Some("a".repeat(64))).unwrap();
    let error = match Diagnostic::open(&config, false) {
        Ok(_) => panic!("enabled diagnostic accepted off Linux"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("requires Linux"));
}

use super::*;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[test]
fn parses_reflect_ring_bypass_mode_fail_closed() {
    assert_eq!(parse_ring_bypass_mode(None), Ok(ReflectRingBypassMode::Off));
    assert_eq!(
        parse_ring_bypass_mode(Some("")),
        Ok(ReflectRingBypassMode::Off)
    );
    assert_eq!(
        parse_ring_bypass_mode(Some("0")),
        Ok(ReflectRingBypassMode::Off)
    );
    assert_eq!(
        parse_ring_bypass_mode(Some("1")),
        Ok(ReflectRingBypassMode::On)
    );
    assert!(parse_ring_bypass_mode(Some("on")).is_err());
    assert!(parse_ring_bypass_mode(Some("true")).is_err());
}

#[test]
fn priority_registry_is_bounded_single_use_and_expiring() {
    let now = Instant::now();
    let a: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:1002".parse().unwrap();
    let mut registry = PriorityRegistry::new(1, Duration::from_millis(10));

    assert_eq!(registry.mark_at(a, now), PriorityMark::Inserted);
    assert_eq!(registry.mark_at(a, now), PriorityMark::Refreshed);
    assert_eq!(registry.mark_at(b, now), PriorityMark::Refused);
    assert!(!registry.take_at(b, now));
    assert!(registry.take_at(a, now));
    assert!(!registry.take_at(a, now));

    assert_eq!(registry.mark_at(a, now), PriorityMark::Inserted);
    assert!(!registry.take_at(a, now + Duration::from_millis(11)));
    assert_eq!(registry.expired, 1);
}

#[test]
fn priority_registry_restores_only_the_consumed_peer() {
    let now = Instant::now();
    let a: SocketAddr = "127.0.0.1:2001".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:2002".parse().unwrap();
    let mut registry = PriorityRegistry::new(2, Duration::from_secs(1));
    assert_eq!(registry.mark_at(a, now), PriorityMark::Inserted);
    assert!(registry.take_at(a, now));
    assert!(!registry.take_at(b, now));
    assert_eq!(registry.restore_at(a, now), PriorityMark::Inserted);
    assert!(registry.take_at(a, now));
}

#[test]
fn priority_registry_is_peer_isolated_and_cancels_failed_reflections() {
    let now = Instant::now();
    let a: SocketAddr = "127.0.0.1:3001".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:3002".parse().unwrap();
    let mut registry = PriorityRegistry::new(2, Duration::from_secs(1));
    assert_eq!(registry.mark_at(a, now), PriorityMark::Inserted);
    assert!(
        !registry.take_at(b, now),
        "another peer cannot consume a's token"
    );
    registry.cancel(a);
    assert!(
        !registry.take_at(a, now),
        "failed reflection leaves no live token"
    );
}

#[test]
fn shared_peer_hints_coalesce_and_cancellation_is_not_connection_owned() {
    let now = Instant::now();
    // Two QUIC connections share one client UDP endpoint. The registry has
    // no CID, packet or reflection identity: either connection can consume
    // the hint, and a failed reflection can cancel the other's mark.
    let shared: SocketAddr = "127.0.0.1:3003".parse().unwrap();
    let mut registry = PriorityRegistry::new(2, Duration::from_secs(1));
    assert_eq!(registry.mark_at(shared, now), PriorityMark::Inserted);
    assert_eq!(registry.mark_at(shared, now), PriorityMark::Refreshed);
    assert_eq!(
        registry.peers.len(),
        1,
        "two marks coalesce into one peer hint"
    );
    assert!(
        registry.take_at(shared, now),
        "any transmit to that peer can consume it"
    );
    assert!(
        !registry.take_at(shared, now),
        "the second connection has no owned hint"
    );
    registry.mark_at(shared, now);
    registry.mark_at(shared, now);
    registry.cancel(shared);
    assert!(
        !registry.take_at(shared, now),
        "one cancellation clears both connections' intent"
    );
}

fn g6_rule() -> DatagramReflectorRuleInput {
    DatagramReflectorRuleInput {
        min_length: 48,
        reply_length: 48,
        matches: vec![
            ReflectorMatchInput {
                offset: 0,
                bytes: vec![0x54, 0x4c],
            },
            ReflectorMatchInput {
                offset: 2,
                bytes: vec![3, 0],
            },
            ReflectorMatchInput {
                offset: 44,
                bytes: vec![1],
            },
        ],
        rewrite: vec![
            op("copy", None, Some(12), Some(28), Some(8), None),
            op("zero", Some(4), None, None, Some(8), None),
            op("nowNs", Some(12), None, None, None, None),
            op("holdNs", Some(36), None, None, None, None),
            op("set", Some(44), None, None, None, Some(2)),
        ],
    }
}

fn op(
    name: &str,
    at: Option<u32>,
    from: Option<u32>,
    to: Option<u32>,
    length: Option<u32>,
    value: Option<u32>,
) -> ReflectorOpInput {
    ReflectorOpInput {
        op: name.to_string(),
        at,
        from,
        to,
        length,
        value,
    }
}

/// A version-3 action stamp exactly as tools/load/latency-stamp.ts writes it.
fn action_stamp(intended: u64, actual: u64, sequence: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..2].copy_from_slice(&0x4c54u16.to_le_bytes());
    bytes[2..4].copy_from_slice(&3u16.to_le_bytes());
    bytes[4..12].copy_from_slice(&intended.to_le_bytes());
    bytes[12..20].copy_from_slice(&actual.to_le_bytes());
    bytes[20..28].copy_from_slice(&sequence.to_le_bytes());
    bytes[44] = 1;
    bytes
}

/// The reflected ack exactly as crates/reference/src/g6_protocol.rs
/// `encode_reflected_ack(echo_actual_ns, server_send_ns, hold_ns, sequence)`
/// lays it out: version 3, intended 0, actual = server send, sequence kept,
/// echoActual at 28, hold at 36, class 2 at 44.
fn expected_ack(echo_actual: u64, server_send: u64, hold: u64, sequence: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 48];
    bytes[0..2].copy_from_slice(&0x4c54u16.to_le_bytes());
    bytes[2..4].copy_from_slice(&3u16.to_le_bytes());
    bytes[12..20].copy_from_slice(&server_send.to_le_bytes());
    bytes[20..28].copy_from_slice(&sequence.to_le_bytes());
    bytes[28..36].copy_from_slice(&echo_actual.to_le_bytes());
    bytes[36..44].copy_from_slice(&hold.to_le_bytes());
    bytes[44] = 2;
    bytes
}

#[test]
fn g6_rule_reproduces_the_reference_reflected_ack_byte_for_byte() {
    let rule = compile(&g6_rule()).expect("valid rule");
    let datagram = action_stamp(10, 20, 30);
    assert!(rule.matches(&datagram));
    let reply = rule.apply(&datagram, 125, 35);
    assert_eq!(reply, expected_ack(20, 125, 35, 30));
}

#[test]
fn non_matching_datagrams_are_not_reflected() {
    let rule = compile(&g6_rule()).expect("valid rule");
    let mut snapshot_class = action_stamp(1, 2, 3);
    snapshot_class[44] = 3;
    assert!(!rule.matches(&snapshot_class));
    let mut wrong_magic = action_stamp(1, 2, 3);
    wrong_magic[0] = 0;
    assert!(!rule.matches(&wrong_magic));
    assert!(!rule.matches(&action_stamp(1, 2, 3)[..47]));
    assert!(!rule.matches(&[]));
}

#[test]
fn reply_is_exactly_reply_length_bytes() {
    let rule = compile(&g6_rule()).expect("valid rule");
    let reply = rule.apply(&action_stamp(1, 2, 3), 0, 0);
    assert_eq!(reply.len(), 48);
}

#[test]
fn validation_refuses_every_out_of_bound_shape() {
    let mut bad_reply_len = g6_rule();
    bad_reply_len.reply_length = 49;
    assert!(matches!(compile(&bad_reply_len), Err(RuleError::Range(_))));

    let mut zero_reply = g6_rule();
    zero_reply.reply_length = 0;
    assert!(matches!(compile(&zero_reply), Err(RuleError::Range(_))));

    let mut too_long = g6_rule();
    too_long.min_length = MAX_REPLY_LENGTH + 1;
    too_long.reply_length = MAX_REPLY_LENGTH + 1;
    assert!(matches!(compile(&too_long), Err(RuleError::Range(_))));

    let mut match_past_min = g6_rule();
    match_past_min.matches.push(ReflectorMatchInput {
        offset: 47,
        bytes: vec![1, 2],
    });
    assert!(matches!(compile(&match_past_min), Err(RuleError::Range(_))));

    let mut empty_match = g6_rule();
    empty_match.matches.clear();
    assert!(matches!(compile(&empty_match), Err(RuleError::Shape(_))));

    let mut too_many_matches = g6_rule();
    for _ in 0..MAX_MATCHES {
        too_many_matches.matches.push(ReflectorMatchInput {
            offset: 0,
            bytes: vec![0x54],
        });
    }
    assert!(matches!(
        compile(&too_many_matches),
        Err(RuleError::Shape(_))
    ));

    let mut op_past_reply = g6_rule();
    op_past_reply
        .rewrite
        .push(op("nowNs", Some(41), None, None, None, None));
    assert!(matches!(compile(&op_past_reply), Err(RuleError::Range(_))));

    let mut copy_past_reply = g6_rule();
    copy_past_reply
        .rewrite
        .push(op("copy", None, Some(44), Some(0), Some(8), None));
    assert!(matches!(
        compile(&copy_past_reply),
        Err(RuleError::Range(_))
    ));

    let mut zero_length_copy = g6_rule();
    zero_length_copy
        .rewrite
        .push(op("copy", None, Some(0), Some(8), Some(0), None));
    assert!(matches!(
        compile(&zero_length_copy),
        Err(RuleError::Range(_))
    ));

    let mut bad_value = g6_rule();
    bad_value
        .rewrite
        .push(op("set", Some(0), None, None, None, Some(256)));
    assert!(matches!(compile(&bad_value), Err(RuleError::Range(_))));

    let mut unknown_op = g6_rule();
    unknown_op
        .rewrite
        .push(op("xor", Some(0), None, None, None, Some(1)));
    assert!(matches!(compile(&unknown_op), Err(RuleError::Shape(_))));

    let mut missing_field = g6_rule();
    missing_field
        .rewrite
        .push(op("set", Some(0), None, None, None, None));
    assert!(matches!(compile(&missing_field), Err(RuleError::Shape(_))));

    let mut too_many_ops = g6_rule();
    for _ in 0..MAX_OPS {
        too_many_ops
            .rewrite
            .push(op("set", Some(0), None, None, None, Some(0)));
    }
    assert!(matches!(compile(&too_many_ops), Err(RuleError::Shape(_))));
}

#[test]
fn overlapping_copy_behaves_like_memmove() {
    let input = DatagramReflectorRuleInput {
        min_length: 8,
        reply_length: 8,
        matches: vec![ReflectorMatchInput {
            offset: 0,
            bytes: vec![1],
        }],
        rewrite: vec![op("copy", None, Some(0), Some(2), Some(4), None)],
    };
    let rule = compile(&input).expect("valid rule");
    let reply = rule.apply(&[1, 2, 3, 4, 5, 6, 7, 8], 0, 0);
    assert_eq!(reply, vec![1, 2, 1, 2, 3, 4, 7, 8]);
}

/// The rule store and the `INSTALLED` counter are process-global, so the
/// tests that mutate them must not interleave.
fn store_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn installed_tracks_owners_with_a_rule() {
    let _guard = store_guard();
    let rule = Arc::new(compile(&g6_rule()).expect("valid rule"));
    assert!(!any_installed());
    set_rule(8001, Some(Arc::clone(&rule))).unwrap();
    assert!(any_installed());
    // Replacing an existing owner's rule leaves the count unchanged.
    set_rule(8001, Some(Arc::clone(&rule))).unwrap();
    assert!(any_installed());
    set_rule(8002, Some(Arc::clone(&rule))).unwrap();
    clear_owner(8002);
    assert!(any_installed());
    // Clearing an owner that never had a rule must not underflow.
    clear_owner(8003);
    assert!(any_installed());
    clear_owner(8001);
    assert!(!any_installed());
    clear_owner(8004);
    assert!(!any_installed());
}

#[test]
fn rule_install_can_retry_after_sender_startup_fails() {
    let _guard = store_guard();
    let rule = Arc::new(compile(&g6_rule()).unwrap());
    let result = queue::install_rule(8010, Arc::clone(&rule), || {
        Err(std::io::ErrorKind::PermissionDenied.into())
    });
    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(rule_for(8010).is_none());
    assert!(!any_installed());
    set_rule(8010, Some(rule)).unwrap();
    assert!(rule_for(8010).is_some());
    clear_owner(8010);
}

#[test]
fn enqueue_refuses_once_the_queue_is_full() {
    let (queue, _rx) = ReflectQueue::detached(2);
    assert!(queue.enqueue(Box::new(|| {})).is_ok());
    assert!(queue.enqueue(Box::new(|| {})).is_ok());
    assert_eq!(queue.enqueue(Box::new(|| {})), Err(ReflectQueueError::Full));
}

#[test]
fn queue_diagnostic_includes_injected_residence_and_releases_rejections() {
    use crate::send_path_diagnostics::{Component, IntervalKind};
    let diagnostics = Component::test_armed("reflector");
    let (tx, rx) = sync_channel(1);
    let queue = ReflectQueue {
        tx,
        diagnostics: Some(Arc::clone(&diagnostics)),
    };
    let inside = Arc::clone(&diagnostics);
    queue
        .enqueue(Box::new(move || {
            // The dequeue has released queue ownership before the send begins.
            assert_eq!(inside.test_snapshot()["gauges"][0]["gauge"]["current"], 0);
            inside
                .start(IntervalKind::ReflectSendCall)
                .unwrap()
                .finish();
        }))
        .unwrap();
    assert_eq!(
        queue.enqueue(Box::new(|| panic!("rejected job ran"))),
        Err(ReflectQueueError::Full)
    );
    assert_eq!(
        diagnostics.test_snapshot()["gauges"][0]["gauge"]["current"],
        1
    );
    std::thread::sleep(std::time::Duration::from_millis(8));
    diagnostics.test_advance(2);
    rx.recv_timeout(std::time::Duration::from_secs(1))
        .unwrap()
        .run();
    let snap = diagnostics.test_snapshot();
    let queue_hist = &snap["phases"][0]["intervals"][0]["histogram"];
    assert_eq!(queue_hist["count"], 1);
    assert_eq!(queue_hist["crossedPhase"], 1);
    assert_eq!(queue_hist["rejected"], 1);
    assert!(
        queue_hist["buckets"].as_array().unwrap()[..13]
            .iter()
            .all(|n| n == 0)
    );
    assert_eq!(snap["phases"][1]["intervals"][1]["histogram"]["count"], 1);
    assert_eq!(snap["gauges"][0]["gauge"]["current"], 0);
    // Two outstanding reservations existed during the failed enqueue attempt.
    assert_eq!(snap["gauges"][0]["gauge"]["phaseHighWater"][1], 2);
    assert_eq!(snap["errors"], 0);
    drop(rx);
    assert_eq!(
        queue.enqueue(Box::new(|| {})),
        Err(ReflectQueueError::Disconnected)
    );
    let snap = diagnostics.test_snapshot();
    assert_eq!(snap["gauges"][0]["gauge"]["current"], 0);
    assert_eq!(
        snap["phases"][1]["intervals"][0]["histogram"]["rejected"],
        1
    );
}

#[test]
fn a_panicking_job_does_not_stop_later_jobs() {
    let queue = ReflectQueue::spawn(4).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<u8>();
    queue
        .enqueue(Box::new(|| panic!("reflected send blew up")))
        .expect("queue has room");
    queue
        .enqueue(Box::new(move || {
            let _ = done_tx.send(7);
        }))
        .expect("queue has room");
    assert_eq!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the job after the panic still runs"),
        7
    );
}

#[test]
fn queued_jobs_reach_the_drain_in_order() {
    let queue = ReflectQueue::spawn(8).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<u8>();
    for n in 0..4u8 {
        let done_tx = done_tx.clone();
        queue
            .enqueue(Box::new(move || {
                let _ = done_tx.send(n);
            }))
            .expect("queue has room");
    }
    drop(done_tx);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    loop {
        match done_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(value) => seen.push(value),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("drain stalled after {seen:?}")
            }
        }
    }
    assert_eq!(seen, vec![0, 1, 2, 3]);
}

#[test]
fn store_is_per_owner_and_clearable() {
    let _guard = store_guard();
    let rule = Arc::new(compile(&g6_rule()).expect("valid rule"));
    set_rule(7001, Some(Arc::clone(&rule))).unwrap();
    assert!(rule_for(7001).is_some());
    assert!(rule_for(7002).is_none());
    set_rule(7001, None).unwrap();
    assert!(rule_for(7001).is_none());
    set_rule(7003, Some(rule)).unwrap();
    clear_owner(7003);
    assert!(rule_for(7003).is_none());
}

#[test]
fn full_registry_reclaims_only_expired_hints_when_admitting_a_new_peer() {
    let now = Instant::now();
    let ttl = Duration::from_millis(10);
    let later = now + Duration::from_millis(1);
    let a = SocketAddr::from(([127, 0, 0, 1], 4001));
    let b = SocketAddr::from(([127, 0, 0, 1], 4002));
    let c = SocketAddr::from(([127, 0, 0, 1], 4003));
    let mut registry = PriorityRegistry::new(2, ttl);
    assert_eq!(registry.mark_at(a, now), PriorityMark::Inserted);
    assert_eq!(registry.mark_at(b, later), PriorityMark::Inserted);
    assert_eq!(registry.mark_at(c, now + ttl), PriorityMark::Refused);
    assert_eq!(registry.expired, 0);
    assert_eq!(registry.mark_at(c, later + ttl), PriorityMark::Inserted);
    assert_eq!(registry.expired, 1);
    assert!(!registry.take_at(a, later + ttl));
    assert!(registry.take_at(b, later + ttl));
    assert!(registry.take_at(c, later + ttl));
    assert_eq!(registry.expired, 1);
}

#[test]
fn full_registry_scans_only_once_a_mark_can_have_expired() {
    let now = Instant::now();
    let ttl = Duration::from_millis(10);
    let mut registry = PriorityRegistry::new(2, ttl);
    let peer = |port| SocketAddr::from(([127, 0, 0, 1], port));
    assert_eq!(registry.mark_at(peer(5001), now), PriorityMark::Inserted);
    // A clock read before the lock can be earlier than the stored marks.
    let early = now - Duration::from_millis(5);
    assert_eq!(registry.mark_at(peer(5002), early), PriorityMark::Inserted);
    for port in 6000..7000 {
        assert_eq!(registry.mark_at(peer(port), now), PriorityMark::Refused);
    }
    assert_eq!(registry.prunes, 0, "fresh marks must not be scanned");
    // Only the early mark has expired here.
    assert_eq!(
        registry.mark_at(peer(5003), early + ttl + Duration::from_millis(1)),
        PriorityMark::Inserted
    );
    assert_eq!((registry.prunes, registry.expired), (1, 1));
    assert!(!registry.take_at(peer(5002), now));
    assert_eq!(registry.oldest_mark, Some(now));
}

#[test]
fn configured_bypass_controls_mark_and_cancel_independently() {
    let peer: SocketAddr = "127.0.0.1:39141".parse().unwrap();
    let enabled = configured_ring_bypass_mode() == ReflectRingBypassMode::On;
    let consume = || {
        priority_registry()
            .lock()
            .unwrap()
            .take_at(peer, Instant::now())
    };
    mark_ring_bypass(peer);
    assert_eq!(consume(), enabled);
    restore_ring_bypass(peer);
    cancel_ring_bypass(peer);
    assert_eq!(consume(), !enabled);
}

#[test]
fn reflector_reports_the_first_panic_before_resuming_work() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let diagnostic = crate::lib_tests::diagnostic_child(false);
        let marker = "a reflected datagram send panicked";
        assert_eq!(diagnostic.matches(marker).count(), 1, "{diagnostic}");
        assert!(
            diagnostic.find(marker).unwrap() < diagnostic.find("next job started").unwrap(),
            "{diagnostic}"
        );
        return;
    }
    let queue = ReflectQueue::spawn(4).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    queue
        .enqueue(Box::new(|| panic!("isolated reflector failure")))
        .unwrap();
    queue
        .enqueue(Box::new(move || {
            eprintln!("next job started");
            tx.send(()).unwrap();
        }))
        .unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
}

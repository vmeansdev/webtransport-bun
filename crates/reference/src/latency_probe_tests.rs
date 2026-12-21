use super::*;

#[test]
fn monotonic_clock_advances() {
    let a = monotonic_ns();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let b = monotonic_ns();
    assert!(b > a, "monotonic clock went backwards: {a} -> {b}");
    assert!(b - a >= 4_000_000, "slept 5ms but only {}ns passed", b - a);
}

#[test]
fn stamp_round_trips_past_u32() {
    let mut buf = [0u8; 64];
    write_stamp(
        &mut buf,
        1_234_567_890_123,
        1_234_567_899_999,
        8_589_934_593,
    );
    let mut expected = [0u8; 36];
    expected[..4].copy_from_slice(&[0x54, 0x4c, 2, 0]);
    expected[4..12].copy_from_slice(&1_234_567_890_123u64.to_le_bytes());
    expected[12..20].copy_from_slice(&1_234_567_899_999u64.to_le_bytes());
    expected[20..28].copy_from_slice(&8_589_934_593u64.to_le_bytes());
    assert_eq!(buf[..36], expected, "v2 wire offsets and widths");
    assert_eq!(
        read_stamp(&buf),
        Some(Stamp {
            version: 2,
            intended_ns: 1_234_567_890_123,
            actual_ns: 1_234_567_899_999,
            sequence: 8_589_934_593,
            echo_actual_ns: 0,
            hold_ns: 0,
            class: CLASS_MOVE,
        })
    );
}

#[test]
fn stamp_rejects_foreign_payloads() {
    let mut short = [0u8; 27];
    short[..4].copy_from_slice(&[0x54, 0x4c, 1, 0]);
    assert_eq!(read_stamp(&short), None);
    let mut buf = [0u8; STAMP_BYTES];
    write_stamp(&mut buf, 1, 2, 3);
    assert!(read_stamp(&buf).is_some());
    buf[0] ^= 0xff;
    assert_eq!(read_stamp(&buf), None);
}

/// The server writes the echo instant into the same payload it received, so
/// the client can split its round trip into legs that sum to it exactly.
#[test]
fn stamp_carries_the_servers_echo_instant() {
    let mut buf = [0u8; STAMP_BYTES];
    write_stamp(&mut buf, 10, 20, 30);
    buf[28..36].copy_from_slice(&9_876_543_210u64.to_le_bytes());
    assert_eq!(
        read_stamp(&buf).map(|s| s.echo_actual_ns),
        Some(9_876_543_210)
    );
}

/// A version-1 payload — an older binary, an older fragment — still decodes,
/// and simply reports no echo instant rather than one measured from zero.
#[test]
fn version_one_stamps_still_decode_without_an_echo_instant() {
    let mut buf = [0u8; 28];
    buf[0..2].copy_from_slice(&[0x54, 0x4c]);
    buf[2..4].copy_from_slice(&1u16.to_le_bytes());
    buf[4..12].copy_from_slice(&11u64.to_le_bytes());
    buf[12..20].copy_from_slice(&22u64.to_le_bytes());
    buf[20..28].copy_from_slice(&33u64.to_le_bytes());
    assert_eq!(
        read_stamp(&buf),
        Some(Stamp {
            version: 1,
            intended_ns: 11,
            actual_ns: 22,
            sequence: 33,
            echo_actual_ns: 0,
            hold_ns: 0,
            class: CLASS_MOVE,
        })
    );
}

/// Version 3 carries the server's dwell and the datagram class, and a v3
/// header that claims more than the frame holds is not ours.
#[test]
fn version_three_carries_hold_and_class() {
    let mut buf = [0u8; STAMP_BYTES_V3];
    write_stamp_v3(&mut buf, 10, 20, 30, CLASS_ACTION);
    let decoded = read_stamp(&buf).expect("v3 stamp decodes");
    assert_eq!(decoded.version, 3);
    assert_eq!(decoded.class, 1);
    assert_eq!(decoded.hold_ns, 0);
    assert_eq!(decoded.actual_ns, 20);

    // The server's half: dwell and class written over the same buffer.
    buf[36..44].copy_from_slice(&4_200_000u64.to_le_bytes());
    buf[44] = 2;
    let reflected = read_stamp(&buf).expect("reflected stamp decodes");
    assert_eq!(reflected.hold_ns, 4_200_000);
    assert_eq!(reflected.class, 2);

    let mut short = [0u8; 47];
    short[0..2].copy_from_slice(&[0x54, 0x4c]);
    short[2..4].copy_from_slice(&3u16.to_le_bytes());
    assert_eq!(read_stamp(&short), None);
}

/// A version-2 payload keeps decoding with the class the G6 rules treat as
/// unremarkable, so adding version 3 cannot silently reclassify old traffic.
#[test]
fn version_two_still_decodes_as_move() {
    let mut buf = [0u8; STAMP_BYTES];
    write_stamp(&mut buf, 1, 2, 3);
    let decoded = read_stamp(&buf).expect("v2 decodes");
    assert_eq!(decoded.version, 2);
    assert_eq!(decoded.class, 0);
    assert_eq!(decoded.hold_ns, 0);
}

/// A version-2 header that claims more than the frame carries is not ours.
#[test]
fn truncated_version_two_stamps_are_rejected() {
    let mut buf = [0u8; 35];
    buf[0..2].copy_from_slice(&[0x54, 0x4c]);
    buf[2..4].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(read_stamp(&buf), None);
}

/// The Rust and TypeScript bucketings must agree, or the client RTT curve
/// and the server ingest curve are drawn on different graph paper.
#[test]
fn bucket_layout_matches_the_typescript_side() {
    assert_eq!(BUCKETS, 9984);
    assert_eq!(bucket_index(0), 0);
    assert_eq!(bucket_index(255), 255);
    assert_eq!(bucket_index(256), 256);
    assert_eq!(bucket_index(257), 257);
    assert_eq!(bucket_index(512), 512);
    assert_eq!(bucket_index(u64::MAX), BUCKETS - 1);
    // Walk the registered boundaries in order, independently of the
    // implementation's leading-zero calculation. Include both edges of
    // each bin so a one-nanosecond shift cannot keep the same verdict.
    let mut lower = 0u64;
    let mut width = 1u64;
    for index in 0..9984 {
        if index >= 512 && index % 256 == 0 {
            width *= 2;
        }
        let upper = lower + width - 1;
        assert_eq!(
            bucket_index(lower),
            index,
            "lower histogram edge at {lower}"
        );
        assert_eq!(
            bucket_index(upper),
            index,
            "upper histogram edge at {upper}"
        );
        lower = upper + 1;
    }
    assert_eq!(lower, 1 << 46);
    assert_eq!(bucket_index(lower), 9983);
    // 0.4% is the resolution the pre-registered 0.2 ms A/B band needs at a
    // tens-of-milliseconds p99.
    for ns in [1_000u64, 15_625_000, 33_300_000, 1_000_000_000] {
        let idx = bucket_index(ns);
        let octave = 63 - ns.leading_zeros();
        let scale = 1u64 << (octave - SUB_BITS);
        assert!(scale as f64 / ns as f64 <= 0.004, "bucket too wide at {ns}");
        assert!(idx < BUCKETS);
        let start = 1u64 << octave;
        let expected = 256 * (octave as usize - 7) + ((ns - start) * 256 / start) as usize;
        assert_eq!(idx, expected, "registered histogram subdivision at {ns}");
    }
    // Strictly non-decreasing across a wide sweep.
    let mut previous = 0usize;
    let mut ns = 1u64;
    while ns < 1 << 40 {
        let idx = bucket_index(ns);
        assert!(idx >= previous, "bucket index regressed at {ns}");
        previous = idx;
        ns = ns + 1 + ns / 7;
    }
}

#[test]
fn json_is_sparse_and_stamps_its_bucketing() {
    let h = AtomicHistogram::new();
    h.record(1_000);
    h.record(1_000);
    h.record(2_000_000);
    let json: serde_json::Value = serde_json::from_str(&h.to_json()).unwrap();
    assert_eq!(json["version"], 2);
    assert_eq!(json["subBits"], 8);
    assert_eq!(json["maxOctave"], 45);
    // Octave 9 starts at 512 with 2 ns bins. Octave 20 starts at 3328 with 4096 ns bins.
    assert_eq!(json["buckets"], serde_json::json!([[756, 2], [3560, 1]]));
    assert_eq!(json["count"], 3);
    assert_eq!(json["recordedTotal"], 3);
}

/// A snapshot taken mid-record must describe itself, not the counter: the
/// percentile reader is driven by `count`, and a count its buckets cannot
/// support silently reports the maximum as every high percentile.
#[test]
fn json_count_comes_from_the_buckets_it_emitted() {
    let h = AtomicHistogram::new();
    h.record(1_000);
    // Model a stale bucket snapshot followed by a newer total read.
    // The writer actually increments the bucket before the total.
    h.total.fetch_add(7, Ordering::Relaxed);
    let json: serde_json::Value = serde_json::from_str(&h.to_json()).unwrap();
    assert_eq!(json["buckets"], serde_json::json!([[756, 1]]));
    assert_eq!(json["count"], 1);
    assert_eq!(json["recordedTotal"], 8);
}

#[test]
fn histogram_counts_negatives_apart() {
    let h = AtomicHistogram::new();
    h.record_signed(-1);
    h.record_signed(i64::MIN);
    h.record_signed(1_000);
    let json: serde_json::Value = serde_json::from_str(&h.to_json()).unwrap();
    assert_eq!(
        json["negative"], 2,
        "negative readings counted independently"
    );
    assert_eq!(json["recordedTotal"], 1);
    assert_eq!(json["count"], 1);
    assert_eq!(json["buckets"], serde_json::json!([[756, 1]]));
}

#[test]
fn stamps_use_the_interoperable_little_endian_layout() {
    let mut stamp = [0xff; 48];
    write_stamp_v3(&mut stamp, 11, 22, 33, CLASS_ACTION);
    let mut expected = [0u8; 48];
    expected[..4].copy_from_slice(&[0x54, 0x4c, 3, 0]);
    expected[4] = 11;
    expected[12] = 22;
    expected[20] = 33;
    expected[44] = 1;
    assert_eq!(stamp, expected);
    expected[28] = 44;
    expected[36] = 55;
    expected[44] = 2;
    let reflected = read_stamp(&expected).unwrap();
    assert_eq!(reflected.echo_actual_ns, 44);
    assert_eq!(reflected.hold_ns, 55);
    assert_eq!(reflected.class, CLASS_ACK);
    for (version, len) in [(1, 28), (2, 36), (3, 48)] {
        expected[2] = version;
        assert!(read_stamp(&expected[..len - 1]).is_none());
        let decoded = read_stamp(&expected[..len]).unwrap();
        assert_eq!(decoded.sequence, 33);
        assert_eq!(decoded.class, if version == 3 { 2 } else { 0 });
    }
    expected[2] = 4;
    assert!(read_stamp(&expected).is_none());
}

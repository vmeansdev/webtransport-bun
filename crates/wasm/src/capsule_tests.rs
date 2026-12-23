use super::*;

#[test]
fn close_round_trips() {
    let bytes = encode_close(0x0102_0304, b"bye");
    match parse_capsule(&bytes) {
        CapsuleParse::Parsed { capsule, consumed } => {
            assert_eq!(consumed, bytes.len());
            assert_eq!(
                capsule,
                Capsule::Close {
                    code: 0x0102_0304,
                    reason: "bye".to_string()
                }
            );
        }
        other => panic!("expected Parsed, got {other:?}"),
    }
}

#[test]
fn drain_round_trips() {
    let bytes = encode_drain();
    assert_eq!(
        parse_capsule(&bytes),
        CapsuleParse::Parsed {
            capsule: Capsule::Drain,
            consumed: bytes.len()
        }
    );
}

#[test]
fn empty_reason_and_zero_code() {
    let bytes = encode_close(0, b"");
    match parse_capsule(&bytes) {
        CapsuleParse::Parsed { capsule, .. } => assert_eq!(
            capsule,
            Capsule::Close {
                code: 0,
                reason: String::new()
            }
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn reason_truncated_at_utf8_boundary() {
    // 400 x 3-byte char = 1200 bytes > 1024. Truncation must not split a
    // char; 1024 / 3 = 341 full chars = 1023 bytes.
    let s = "√".repeat(400); // U+221A is 3 bytes in UTF-8
    assert_eq!(s.len(), 1200);
    let bytes = encode_close(7, s.as_bytes());
    match parse_capsule(&bytes) {
        CapsuleParse::Parsed {
            capsule: Capsule::Close { code, reason },
            ..
        } => {
            assert_eq!(code, 7);
            assert_eq!(reason, "√".repeat(341));
            assert_eq!(reason.len(), 1023);
            assert!(reason.chars().all(|c| c == '√'));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn max_length_reason_is_accepted() {
    let reason = vec![b'a'; 1024];
    let bytes = encode_close(1, &reason);
    match parse_capsule(&bytes) {
        CapsuleParse::Parsed {
            capsule: Capsule::Close { reason, .. },
            ..
        } => assert_eq!(reason, "a".repeat(1024)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn over_length_close_value_rejected() {
    // Hand-craft a close capsule whose declared value length exceeds the cap.
    let mut bytes = Vec::new();
    varint::encode(CAPSULE_CLOSE_WT_SESSION, &mut bytes);
    varint::encode(1029, &mut bytes);
    bytes.extend(std::iter::repeat_n(0u8, 1029));
    assert_eq!(
        parse_capsule(&bytes),
        CapsuleParse::Error(CapsuleError::TooLarge)
    );
}

#[test]
fn short_close_value_rejected() {
    let mut bytes = Vec::new();
    varint::encode(CAPSULE_CLOSE_WT_SESSION, &mut bytes);
    varint::encode(3, &mut bytes); // < 4 bytes
    bytes.extend_from_slice(&[0, 0, 0]);
    assert_eq!(
        parse_capsule(&bytes),
        CapsuleParse::Error(CapsuleError::CloseLength)
    );
}

#[test]
fn invalid_utf8_reason_rejected() {
    let mut value = Vec::new();
    value.extend_from_slice(&1u32.to_be_bytes());
    value.push(0xff); // invalid UTF-8
    let bytes = encode_capsule(CAPSULE_CLOSE_WT_SESSION, &value);
    assert_eq!(
        parse_capsule(&bytes),
        CapsuleParse::Error(CapsuleError::CloseUtf8)
    );
}

#[test]
fn unknown_capsule_is_skipped() {
    let bytes = encode_capsule(0x1234, b"whatever");
    match parse_capsule(&bytes) {
        CapsuleParse::Skipped { consumed } => assert_eq!(consumed, bytes.len()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn fragmented_capsule_reassembles() {
    let full = encode_close(0xdead_beef, b"fragmented reason string");
    // Feed the capsule one byte at a time; only the last byte completes it.
    let mut asm = CapsuleAssembler::new();
    for (i, b) in full.iter().enumerate() {
        asm.push(&[*b]);
        let got = asm.next_capsule().unwrap();
        if i + 1 < full.len() {
            assert_eq!(got, None, "capsule completed early at byte {i}");
        } else {
            assert_eq!(
                got,
                Some(Capsule::Close {
                    code: 0xdead_beef,
                    reason: "fragmented reason string".to_string()
                })
            );
        }
    }
}

#[test]
fn assembler_pops_multiple_and_skips_unknown() {
    let mut stream = Vec::new();
    stream.extend_from_slice(&encode_drain());
    stream.extend_from_slice(&encode_capsule(0x1234, b"skip me"));
    stream.extend_from_slice(&encode_close(9, b"end"));
    // Split the concatenation at an awkward offset to exercise reassembly.
    let mut asm = CapsuleAssembler::new();
    asm.push(&stream[..3]);
    asm.push(&stream[3..]);
    assert_eq!(asm.next_capsule().unwrap(), Some(Capsule::Drain));
    assert_eq!(
        asm.next_capsule().unwrap(),
        Some(Capsule::Close {
            code: 9,
            reason: "end".to_string()
        })
    );
    assert_eq!(asm.next_capsule().unwrap(), None);
}

#[test]
fn many_tiny_capsules_in_one_feed_move_a_bounded_number_of_bytes() {
    // Back-to-back feeds of empty unknown capsules (2 bytes each), under the
    // per-push cap. With front-draining each capsule memmoved the whole
    // remainder; a cursor moves nothing for a fully consumed feed.
    let feed: Vec<u8> = std::iter::repeat_n([0x3fu8, 0x00], MAX_CAPSULES_PER_PUSH - 1)
        .flatten()
        .collect();
    let mut asm = CapsuleAssembler::new();
    for _ in 0..512 {
        asm.push(&feed);
        assert_eq!(asm.next_capsule().unwrap(), None);
        assert_eq!(asm.buffered(), 0);
    }
    assert_eq!(asm.bytes_moved, 0);
}

#[test]
fn partial_capsule_is_compacted_once_per_feed_not_once_per_capsule() {
    let mut payload: Vec<u8> = std::iter::repeat_n([0x3fu8, 0x00], 1000)
        .flatten()
        .collect();
    let close = encode_close(7, b"split");
    payload.extend_from_slice(&close[..3]);
    let mut asm = CapsuleAssembler::new();
    asm.push(&payload);
    assert_eq!(asm.next_capsule().unwrap(), None);
    assert_eq!(asm.buffered(), 3);
    asm.push(&close[3..]);
    assert_eq!(
        asm.next_capsule().unwrap(),
        Some(Capsule::Close {
            code: 7,
            reason: "split".to_string()
        })
    );
    assert_eq!(asm.buffered(), 0);
    // The consumed prefix must be reclaimed on push, leaving only the three partial bytes to move.
    assert_eq!(asm.bytes_moved, 3);
}

#[test]
fn capsule_count_per_push_is_capped_and_resets_on_the_next_push() {
    let unknown = encode_capsule(0x3f, &[]);
    let close = encode_close(1, b"x");
    let mut asm = CapsuleAssembler::new();
    // The cap-th capsule is still handled.
    let mut feed = unknown.repeat(1023);
    feed.extend_from_slice(&close);
    asm.push(&feed);
    assert!(matches!(
        asm.next_capsule(),
        Ok(Some(Capsule::Close { .. }))
    ));

    let mut asm = CapsuleAssembler::new();
    let mut feed = unknown.repeat(1024);
    feed.extend_from_slice(&close);
    asm.push(&feed);
    assert_eq!(asm.next_capsule(), Err(CapsuleError::TooMany));

    // A fresh push starts a fresh budget.
    let mut asm = CapsuleAssembler::new();
    asm.push(&unknown.repeat(1024));
    assert_eq!(asm.next_capsule().unwrap(), None);
    asm.push(&close);
    assert!(matches!(
        asm.next_capsule(),
        Ok(Some(Capsule::Close { .. }))
    ));
}

#[test]
fn only_the_first_drain_is_reported() {
    let mut asm = CapsuleAssembler::new();
    assert!(asm.note_drain());
    assert!(!asm.note_drain());
    assert!(!asm.note_drain());
}

#[test]
fn drain_with_a_payload_is_rejected() {
    let bytes = encode_capsule(CAPSULE_DRAIN_WT_SESSION, b"x");
    assert_eq!(
        parse_capsule(&bytes),
        CapsuleParse::Error(CapsuleError::DrainPayload)
    );
}

#[test]
fn data_frame_wrapping_round_trips() {
    let frame = close_data_frame(0x11, b"hi");
    // DATA frame: type(0x00) + len + capsule bytes.
    let (ftype, n1) = varint::decode(&frame).unwrap();
    assert_eq!(ftype, 0x00);
    let (flen, n2) = varint::decode(&frame[n1..]).unwrap();
    let payload = &frame[n1 + n2..n1 + n2 + flen as usize];
    assert_eq!(
        parse_capsule(payload),
        CapsuleParse::Parsed {
            capsule: Capsule::Close {
                code: 0x11,
                reason: "hi".to_string()
            },
            consumed: payload.len()
        }
    );
}

#[test]
fn parser_never_panics_on_arbitrary_bytes() {
    // Deterministic fuzz: xorshift over many lengths and payloads.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rng = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..20_000 {
        let len = (rng() % 2100) as usize;
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push((rng() & 0xff) as u8);
        }
        // Single-shot parse must never panic.
        let _ = parse_capsule(&buf);
        // Assembler fed in random splits must never panic and stay bounded.
        let mut asm = CapsuleAssembler::new();
        let mid = if len == 0 {
            0
        } else {
            (rng() as usize) % (len + 1)
        };
        asm.push(&buf[..mid]);
        let _ = asm.next_capsule();
        asm.push(&buf[mid..]);
        loop {
            match asm.next_capsule() {
                Ok(Some(_)) => continue,
                Ok(None) => {
                    // Two QUIC varints of at most eight bytes and a 1028-byte
                    // value, missing at least one byte if still incomplete.
                    assert!(asm.buffered() < 8 + 8 + 1028);
                    break;
                }
                Err(_) => break,
            }
        }
        assert!(asm.buffered() <= buf.len());
    }
}

const ALL_FLOW: [(FlowCapsule, u64); 6] = [
    (FlowCapsule::MaxData, CAPSULE_WT_MAX_DATA),
    (FlowCapsule::MaxStreamsBidi, CAPSULE_WT_MAX_STREAMS_BIDI),
    (FlowCapsule::MaxStreamsUni, CAPSULE_WT_MAX_STREAMS_UNI),
    (FlowCapsule::DataBlocked, CAPSULE_WT_DATA_BLOCKED),
    (
        FlowCapsule::StreamsBlockedBidi,
        CAPSULE_WT_STREAMS_BLOCKED_BIDI,
    ),
    (
        FlowCapsule::StreamsBlockedUni,
        CAPSULE_WT_STREAMS_BLOCKED_UNI,
    ),
];

fn raw_capsule(kind: u64, value: &[u8]) -> Vec<u8> {
    encode_capsule(kind, value)
}

/// The capsule bytes inside a DATA frame produced by an encoder.
fn unwrap_data_frame(frame: &[u8]) -> &[u8] {
    let (ty, n1) = varint::decode(frame).unwrap();
    assert_eq!(ty, 0x00);
    let (len, n2) = varint::decode(&frame[n1..]).unwrap();
    assert_eq!(frame.len(), n1 + n2 + len as usize);
    &frame[n1 + n2..]
}

#[test]
fn flow_capsule_type_codes_match_the_draft() {
    assert_eq!(CAPSULE_WT_MAX_DATA, 0x190B_4D3D);
    assert_eq!(CAPSULE_WT_MAX_STREAM_DATA, 0x190B_4D3E);
    assert_eq!(CAPSULE_WT_MAX_STREAMS_BIDI, 0x190B_4D3F);
    assert_eq!(CAPSULE_WT_MAX_STREAMS_UNI, 0x190B_4D40);
    assert_eq!(CAPSULE_WT_DATA_BLOCKED, 0x190B_4D41);
    assert_eq!(CAPSULE_WT_STREAM_DATA_BLOCKED, 0x190B_4D42);
    assert_eq!(CAPSULE_WT_STREAMS_BLOCKED_BIDI, 0x190B_4D43);
    assert_eq!(CAPSULE_WT_STREAMS_BLOCKED_UNI, 0x190B_4D44);
}

#[test]
fn every_flow_capsule_round_trips_including_extreme_values() {
    for (kind, _) in ALL_FLOW {
        for v in [0u64, 1, 1 << 60, (1 << 62) - 1] {
            let frame = flow_capsule_data_frame(kind, v);
            let bytes = unwrap_data_frame(&frame);
            assert_eq!(
                parse_capsule(bytes),
                CapsuleParse::Parsed {
                    capsule: Capsule::Flow {
                        kind,
                        value: Some(v)
                    },
                    consumed: bytes.len()
                },
                "{kind:?} {v}"
            );
        }
    }
}

#[test]
fn flow_capsule_with_trailing_bytes_empty_or_truncated_value_is_malformed() {
    for (kind, ty) in ALL_FLOW {
        let mut trailing = Vec::new();
        varint::encode(5, &mut trailing);
        trailing.push(0);
        let truncated = [0x80u8, 0x00]; // 4-byte varint cut short
        for value in [&trailing[..], &[][..], &truncated[..]] {
            let bytes = raw_capsule(ty, value);
            assert_eq!(
                parse_capsule(&bytes),
                CapsuleParse::Parsed {
                    capsule: Capsule::Flow { kind, value: None },
                    consumed: bytes.len()
                },
                "{kind:?} {value:?}"
            );
        }
    }
}

#[test]
fn per_stream_flow_capsules_parse_as_per_stream_whatever_the_value() {
    for ty in [CAPSULE_WT_MAX_STREAM_DATA, CAPSULE_WT_STREAM_DATA_BLOCKED] {
        for value in [&[][..], &[1, 2, 3][..]] {
            let bytes = raw_capsule(ty, value);
            assert_eq!(
                parse_capsule(&bytes),
                CapsuleParse::Parsed {
                    capsule: Capsule::PerStreamFlow,
                    consumed: bytes.len()
                }
            );
        }
    }
}

#[test]
fn unrelated_unknown_capsule_is_still_skipped() {
    let bytes = raw_capsule(0x190B_4D45, &[1]);
    assert_eq!(
        parse_capsule(&bytes),
        CapsuleParse::Skipped {
            consumed: bytes.len()
        }
    );
}

#[test]
fn flow_capsule_split_across_pushes_is_returned_once_complete() {
    let frame = flow_capsule_data_frame(FlowCapsule::MaxStreamsUni, 1 << 40);
    let bytes = unwrap_data_frame(&frame);
    let (a, b) = bytes.split_at(bytes.len() / 2);
    let mut asm = CapsuleAssembler::new();
    asm.push(a);
    assert_eq!(asm.next_capsule(), Ok(None));
    asm.push(b);
    assert_eq!(
        asm.next_capsule(),
        Ok(Some(Capsule::Flow {
            kind: FlowCapsule::MaxStreamsUni,
            value: Some(1 << 40)
        }))
    );
    assert_eq!(asm.next_capsule(), Ok(None));
}

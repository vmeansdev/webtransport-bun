use super::*;

/// Deterministic, dependency-free xorshift64* PRNG for reproducible
/// robustness fuzzing of the hand-rolled parsers.
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = (self.next_u64() as usize) % (max_len + 1);
        (0..len).map(|_| self.next_u64() as u8).collect()
    }
}

// Robustness fuzz: feed many random + adversarial byte sequences to every
// hand-rolled H3/QPACK parser and assert none panics (a panic in wasm
// aborts and poisons the whole registry). Returning None/Some is fine — the
// property under test is "never panics on hostile input".
#[test]
fn parsers_never_panic_on_random_input() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..200_000 {
        let buf = rng.bytes(64);
        let _ = crate::varint::decode(&buf);
        let _ = qpack_int_decode(&buf, (rng.next_u64() as u8 & 7) + 1);
        let _ = parse_settings(&buf);
        let _ = decode_literal_headers(&buf);
        let mut dec = QpackDecoder::default();
        let _ = feed_encoder_stream(&mut dec, &buf);
        let _ = decode_field_section(&buf, &dec);
        let _ = unwrap_datagram(&buf);
    }
}

// Structured adversarial inputs: valid-looking frames with mutated /
// maximal varint length fields, all-continuation QPACK integers, and
// truncations — the paths most likely to overflow or over-allocate.
#[test]
fn parsers_never_panic_on_structured_adversarial_input() {
    // QPACK integer with the maximum continuation run.
    let mut overlong = vec![0xffu8];
    overlong.extend(std::iter::repeat_n(0x80u8, 64));
    overlong.push(0x00);
    assert!(qpack_int_decode(&overlong, 8).is_none());

    // SETTINGS payload whose declared varint lengths are maximal.
    let mut settings = Vec::new();
    crate::varint::encode(u64::MAX, &mut settings); // id
    crate::varint::encode(u64::MAX, &mut settings); // value
    let _ = parse_settings(&settings);

    // Truncations of a valid datagram wrapper must not panic.
    let wrapped = wrap_datagram(8, b"payload");
    for cut in 0..=wrapped.len() {
        let _ = unwrap_datagram(&wrapped[..cut]);
    }
}

#[test]
fn control_preamble_roundtrips_settings() {
    let buf = encode_control_preamble(16);
    let (st, n0) = varint::decode(&buf).unwrap();
    assert_eq!(st, 0);
    let rest = &buf[n0..];
    let (ft, n1) = varint::decode(rest).unwrap();
    assert_eq!(ft, 4);
    let rest = &rest[n1..];
    let (len, n2) = varint::decode(rest).unwrap();
    let payload = &rest[n2..n2 + len as usize];
    let s = parse_settings(payload).unwrap();
    assert!(s.webtransport && s.h3_datagram && s.connect_protocol);
    assert_eq!(s.max_sessions, 16);
    // Default preamble stays Chromium-safe (zero dynamic table).
    assert_eq!(s.qpack_max_table_capacity, 0);
    assert_eq!(s.qpack_blocked_streams, 0);

    let buf_dyn = encode_control_preamble_with(16, &QpackLocalSettings::default());
    let rest = &buf_dyn[varint::decode(&buf_dyn).unwrap().1..];
    let (ft, n1) = varint::decode(rest).unwrap();
    assert_eq!(ft, 4);
    let rest = &rest[n1..];
    let (len, n2) = varint::decode(rest).unwrap();
    let s_dyn = parse_settings(&rest[n2..n2 + len as usize]).unwrap();
    assert_eq!(s_dyn.qpack_max_table_capacity, 4096);
    assert_eq!(s_dyn.qpack_blocked_streams, 16);
}

#[test]
fn max_sessions_uses_chromium_draft07_codepoint() {
    // Regression: the setting id must be the real draft-07/Chromium
    // SETTINGS_WEBTRANS_MAX_SESSIONS_DRAFT07 (0xc671706a). A self-consistent
    // round-trip through our own parser can't catch a fabricated id, so
    // assert the exact varint bytes appear on the wire.
    assert_eq!(setting::WEBTRANSPORT_MAX_SESSIONS, 0xc671_706a);
    let buf = encode_control_preamble(42);
    // Eight-byte QUIC varint for draft-07 followed by the one-byte limit.
    assert!(
        settings_payload(&buf)
            .windows(9)
            .any(|w| w == [0xc0, 0, 0, 0, 0xc6, 0x71, 0x70, 0x6a, 42])
    );
}

#[test]
fn control_preamble_can_advertise_zero_qpack_for_compat() {
    let buf = encode_control_preamble_with(1, &QpackLocalSettings::disabled());
    let (st, n0) = varint::decode(&buf).unwrap();
    assert_eq!(st, 0);
    let rest = &buf[n0..];
    let (ft, n1) = varint::decode(rest).unwrap();
    assert_eq!(ft, 4);
    let rest = &rest[n1..];
    let (len, n2) = varint::decode(rest).unwrap();
    let payload = &rest[n2..n2 + len as usize];
    let s = parse_settings(payload).unwrap();
    assert_eq!(s.qpack_max_table_capacity, 0);
    assert_eq!(s.qpack_blocked_streams, 0);
}

fn settings_payload(preamble: &[u8]) -> &[u8] {
    let (_, n0) = varint::decode(preamble).unwrap();
    let rest = &preamble[n0..];
    let (_, n1) = varint::decode(rest).unwrap();
    let rest = &rest[n1..];
    let (len, n2) = varint::decode(rest).unwrap();
    &rest[n2..n2 + len as usize]
}

fn encode_pairs(pairs: &[(u64, u64)]) -> Vec<u8> {
    let mut payload = Vec::new();
    for &(id, val) in pairs {
        varint::encode(id, &mut payload);
        varint::encode(val, &mut payload);
    }
    payload
}

#[test]
fn safari_settings_fill_the_flow_control_fields() {
    let s = parse_settings(&encode_pairs(&[
        (0x1, 16383),
        (0x7, 100),
        (0x33, 1),
        (0x1f * 12345 + 0x21, 0),
        (0xc671_706a, 1),
        (0x14e9_cd29, 1),
        (0x2b61, 8_388_608),
        (0x2b64, 100),
        (0x2b65, 100),
    ]))
    .unwrap();
    assert_eq!(s.max_sessions, 1);
    assert_eq!(s.max_sessions_d13, 1);
    let asymmetric = parse_settings(&encode_pairs(&[(0xc671_706a, 3), (0x14e9_cd29, 7)])).unwrap();
    assert_eq!(
        (asymmetric.max_sessions, asymmetric.max_sessions_d13),
        (3, 7),
        "distinct draft limits must not alias"
    );
    assert_eq!(s.wt_initial_max_data, 8_388_608);
    assert_eq!(s.wt_initial_max_streams_uni, 100);
    assert_eq!(s.wt_initial_max_streams_bidi, 100);
    assert_eq!(s.qpack_max_table_capacity, 16383);
    assert_eq!(s.qpack_blocked_streams, 100);
    assert!(s.h3_datagram);
}

#[test]
fn firefox_settings_leave_the_flow_control_fields_zero() {
    let s = parse_settings(&encode_pairs(&[
        (0x1, 65536),
        (0x7, 20),
        (0x2b60_3742, 1),
        (0xffd277, 1),
        (0x33, 1),
        (0x8, 1),
    ]))
    .unwrap();
    assert!(s.webtransport);
    assert_eq!(s.max_sessions, 0);
    assert_eq!(s.max_sessions_d13, 0);
    assert_eq!(s.wt_initial_max_data, 0);
    assert_eq!(s.wt_initial_max_streams_uni, 0);
    assert_eq!(s.wt_initial_max_streams_bidi, 0);
    assert_eq!(s.max_sessions_any(), 0);
}

#[test]
fn max_sessions_any_is_the_larger_codepoint() {
    let with = |a, b| PeerSettings {
        max_sessions: a,
        max_sessions_d13: b,
        ..PeerSettings::default()
    };
    assert_eq!(with(2, 0).max_sessions_any(), 2);
    assert_eq!(with(0, 3).max_sessions_any(), 3);
    assert_eq!(with(5, 3).max_sessions_any(), 5);
    assert_eq!(with(3, 5).max_sessions_any(), 5);
    assert_eq!(with(1, 1).max_sessions_any(), 1);
}

#[test]
fn extra_settings_are_appended_and_round_trip() {
    let qpack = QpackLocalSettings::disabled();
    let extra = [
        (0x2b64, 1u64 << 60),
        (0x2b65, 1 << 59),
        (0x2b61, (1 << 62) - 1),
    ];
    let buf = encode_control_preamble_with_extra(2, &qpack, &extra);
    let s = parse_settings(settings_payload(&buf)).unwrap();
    assert_eq!(s.max_sessions, 2);
    assert_eq!(s.wt_initial_max_streams_uni, 1 << 60);
    assert_eq!(s.wt_initial_max_streams_bidi, 1 << 59);
    assert_eq!(s.wt_initial_max_data, (1 << 62) - 1);
    // A zero-valued WT_INITIAL setting still breaks Safari. Check wire
    // presence separately from the receiver's defaults for missing keys.
    let preamble = encode_control_preamble_with(2, &qpack);
    let mut rest = settings_payload(&preamble);
    let plain = parse_settings(rest).unwrap();
    while !rest.is_empty() {
        let (key, n) = varint::decode(rest).unwrap();
        let (_, m) = varint::decode(&rest[n..]).unwrap();
        assert!(
            !matches!(key, 0x2b61 | 0x2b64 | 0x2b65),
            "WT_INITIAL must be absent on wire: {key:#x}"
        );
        rest = &rest[n + m..];
    }
    assert_eq!(plain.wt_initial_max_data, 0);
    assert_eq!(plain.max_sessions, 2);
}

#[test]
fn advertised_settings_capacity_matches_decoder_default() {
    let buf = encode_control_preamble(2);
    let rest = &buf[varint::decode(&buf).unwrap().1..];
    let (ft, n1) = varint::decode(rest).unwrap();
    assert_eq!(ft, 4);
    let rest = &rest[n1..];
    let (len, n2) = varint::decode(rest).unwrap();
    let s = parse_settings(&rest[n2..n2 + len as usize]).unwrap();
    let dec = QpackDecoder::default();
    assert_eq!(s.qpack_max_table_capacity, dec.max_table_capacity());
    assert_eq!(s.qpack_blocked_streams, dec.max_blocked_streams());
    assert_eq!(s.qpack_max_table_capacity, 0);
    assert_eq!(s.qpack_blocked_streams, 0);

    let settings = QpackLocalSettings::default();
    let buf_dyn = encode_control_preamble_with(2, &settings);
    let rest = &buf_dyn[varint::decode(&buf_dyn).unwrap().1..];
    let (ft, n1) = varint::decode(rest).unwrap();
    assert_eq!(ft, 4);
    let rest = &rest[n1..];
    let (len, n2) = varint::decode(rest).unwrap();
    let s_dyn = parse_settings(&rest[n2..n2 + len as usize]).unwrap();
    let dec_dyn = QpackDecoder::new(&settings);
    assert_eq!(s_dyn.qpack_max_table_capacity, dec_dyn.max_table_capacity());
    assert_eq!(s_dyn.qpack_blocked_streams, dec_dyn.max_blocked_streams());
}

fn qpack_test_decoder() -> QpackDecoder {
    QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    })
}

#[test]
fn encoder_stream_literal_name_overlong_length_is_invalid() {
    // 01 H=0 nameLen prefix 31 + continuation: declares a ~4 GiB name.
    let mut dec = qpack_test_decoder();
    let data = [0x5f, 0xff, 0xff, 0xff, 0xff, 0x0f];
    assert!(matches!(
        feed_encoder_stream(&mut dec, &data),
        Err(QpackError::Invalid)
    ));
}

#[test]
fn encoder_stream_literal_name_value_overlong_length_is_invalid() {
    // Name "a" is complete; the value declares a ~4 GiB length.
    let mut dec = qpack_test_decoder();
    let data = [0x41, b'a', 0x7f, 0xff, 0xff, 0xff, 0xff, 0x0f];
    assert!(matches!(
        feed_encoder_stream(&mut dec, &data),
        Err(QpackError::Invalid)
    ));
}

#[test]
fn encoder_stream_name_ref_overlong_value_length_is_invalid() {
    // Insert With Name Reference, static index 1, value declares ~4 GiB.
    let mut dec = qpack_test_decoder();
    let data = [0xc1, 0x7f, 0xff, 0xff, 0xff, 0xff, 0x0f];
    assert!(matches!(
        feed_encoder_stream(&mut dec, &data),
        Err(QpackError::Invalid)
    ));
}

#[test]
fn encoder_stream_in_range_incomplete_instruction_waits() {
    let mut dec = qpack_test_decoder();
    // Literal name declares 10 bytes but only 2 arrive.
    assert_eq!(
        feed_encoder_stream(&mut dec, &[0x4a, b'a', b'b']).unwrap(),
        0
    );
    // Name-reference value declares 10 bytes but none arrive.
    assert_eq!(feed_encoder_stream(&mut dec, &[0xc1, 0x0a]).unwrap(), 0);
    // Literal name complete, value length present but bytes missing.
    assert_eq!(
        feed_encoder_stream(&mut dec, &[0x41, b'a', 0x05, b'x']).unwrap(),
        0
    );
}

#[test]
fn dynamic_qpack_insert_index_roundtrip() {
    let mut enc = QpackEncoder::new(4096);
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    });

    let mut enc_stream = enc.set_capacity_instruction(4096).unwrap();
    enc_stream.extend(
        enc.insert_literal_instruction(":protocol", "webtransport")
            .unwrap(),
    );
    let consumed = feed_encoder_stream(&mut dec, &enc_stream).unwrap();
    assert_eq!(consumed, enc_stream.len());
    assert_eq!(dec.table().insert_count(), 1);
    assert_eq!(
        dec.table().get_absolute(1),
        Some((":protocol", "webtransport"))
    );

    let section = enc.encode_indexed_newest_section().unwrap();
    let (hdrs, ric) = decode_field_section(&section, &dec).unwrap();
    assert_eq!(ric, 1);
    assert_eq!(hdrs, vec![(":protocol".into(), "webtransport".into())]);
    let ack = encode_section_acknowledgement(0);
    assert_eq!(ack, [0x80]);
    let ici = encode_insert_count_increment(1);
    let (n, instructions) = decoder_instructions(&ici).unwrap();
    assert_eq!(n, ici.len());
    assert_eq!(instructions, [DecoderInstruction::InsertCountIncrement(1)]);
}

#[test]
fn peer_ici_advances_encoder_known_received_count() {
    let mut enc = QpackEncoder::new(4096);
    enc.set_capacity_instruction(4096).unwrap();
    enc.insert_literal_instruction(":method", "CONNECT")
        .unwrap();
    assert_eq!(enc.known_received_count(), 0);
    enc.note_peer_ici(1).unwrap();
    assert_eq!(enc.known_received_count(), 1);
    // More than was inserted is an error and changes nothing.
    assert_eq!(enc.note_peer_ici(99), Err(QpackError::Invalid));
    assert_eq!(enc.known_received_count(), 1);
    assert_eq!(enc.note_peer_ici(u64::MAX), Err(QpackError::Invalid));
    assert_eq!(enc.known_received_count(), 1);
    enc.insert_literal_instruction("x", "y").unwrap();
    enc.note_peer_ici(1).unwrap();
    assert_eq!(enc.known_received_count(), enc.table.insert_count());
    enc.insert_literal_instruction("ack", "next").unwrap();
    enc.note_section_ack(enc.table.insert_count());
    assert_eq!(enc.known_received_count(), enc.table.insert_count());
}

#[test]
fn encode_connect_request_with_indexes_when_capacity_nonzero() {
    let mut enc = QpackEncoder::new(4096);
    let encoded = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    assert!(encoded.ric > 0);
    assert!(!encoded.encoder_stream.is_empty());

    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    });
    let n = feed_encoder_stream(&mut dec, &encoded.encoder_stream).unwrap();
    assert_eq!(n, encoded.encoder_stream.len());
    // Strip H3 HEADERS frame wrapper to get field section.
    let (ft, n0) = varint::decode(&encoded.headers_frame).unwrap();
    assert_eq!(ft, 1);
    let rest = &encoded.headers_frame[n0..];
    let (len, n2) = varint::decode(rest).unwrap();
    let section = &rest[n2..n2 + len as usize];
    let (hdrs, ric) = decode_field_section(section, &dec).unwrap();
    assert_eq!(ric, encoded.ric);
    assert!(hdrs.iter().any(|(n, v)| n == ":method" && v == "CONNECT"));
    assert!(
        hdrs.iter()
            .any(|(n, v)| n == ":protocol" && v == "webtransport")
    );
}

/// Decoder whose table holds one `value_len`-byte entry, and a section of
/// `refs` one-byte indexed references to it.
fn section_of_refs_to_one_big_entry(value_len: usize, refs: usize) -> (QpackDecoder, Vec<u8>) {
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 65536,
        max_blocked_streams: 16,
    });
    let mut enc_stream = Vec::new();
    qpack_int(0x20, 5, 65536, &mut enc_stream);
    qpack_int(0x40, 5, 1, &mut enc_stream);
    enc_stream.push(b'x');
    qpack_int(0x00, 7, value_len as u64, &mut enc_stream);
    enc_stream.extend(std::iter::repeat_n(b'v', value_len));
    assert_eq!(
        feed_encoder_stream(&mut dec, &enc_stream).unwrap(),
        enc_stream.len()
    );
    // RIC 1 with MaxEntries 2048 encodes as 2; Base = RIC.
    let mut section = vec![0x02, 0x00];
    section.extend(std::iter::repeat_n(0x80, refs));
    (dec, section)
}

#[test]
fn a_small_section_cannot_expand_past_the_decoded_budget() {
    let (dec, section) = section_of_refs_to_one_big_entry(40_000, 1000);
    assert!(section.len() < 1100);
    let mut decoded = Vec::new();
    assert_eq!(
        decode_field_section_into(&section, &dec, &mut decoded),
        Err(QpackError::TooLarge)
    );
    // 40 KB per field: the second one crosses 64 KiB, so decoding stops there.
    assert_eq!(decoded.len(), 1);
    assert_eq!(
        decode_field_section(&section, &dec),
        Err(QpackError::TooLarge)
    );
}

#[test]
fn a_section_within_the_budget_decodes_in_full() {
    let (dec, section) = section_of_refs_to_one_big_entry(1000, 60);
    let (headers, ric) = decode_field_section(&section, &dec).unwrap();
    assert_eq!((headers.len(), ric), (60, 1));
}

#[test]
fn a_static_only_section_over_the_field_count_cap_is_rejected() {
    let dec = QpackDecoder::disabled();
    let mut section = vec![0x00, 0x00];
    // Indexed static `:method CONNECT` (index 15), one byte per field.
    assert_eq!(MAX_FIELD_COUNT, 256);
    section.extend(std::iter::repeat_n(0xc0 | 15, MAX_FIELD_COUNT));
    assert_eq!(
        decode_field_section(&section, &dec).unwrap().0.len(),
        MAX_FIELD_COUNT
    );
    section.push(0xc0 | 15);
    let mut decoded = Vec::new();
    assert_eq!(
        decode_field_section_into(&section, &dec, &mut decoded),
        Err(QpackError::TooLarge)
    );
    assert_eq!(decoded.len(), MAX_FIELD_COUNT);
}

#[test]
fn a_long_literal_value_over_the_budget_is_rejected() {
    let dec = QpackDecoder::disabled();
    // RFC 9114 §4.2.2 includes the name and 32 bytes per field.
    let value = "p".repeat(65_536 - 5 - 32);
    let mut exact = vec![0, 0];
    qpack_literal(":path", &value, &mut exact);
    assert_eq!(
        decode_field_section(&exact, &dec),
        Ok((vec![(":path".into(), value.clone().into())], 0)),
        "exact 64 KiB decoded section must fit"
    );
    let mut over = vec![0, 0];
    qpack_literal(":path", &(value + "p"), &mut over);
    assert_eq!(
        decode_field_section(&over, &dec),
        Err(QpackError::TooLarge),
        "one decoded byte beyond 64 KiB must fail"
    );
    let mut section = vec![0x00, 0x00];
    qpack_literal(":path", &"p".repeat(MAX_FIELD_SECTION_SIZE), &mut section);
    assert_eq!(
        decode_field_section(&section, &dec),
        Err(QpackError::TooLarge)
    );
}

#[test]
fn a_large_but_legitimate_connect_request_still_decodes() {
    let path = format!("/{}", "a".repeat(8000));
    let frame = encode_connect_request("example.com", &path);
    let (_, n0) = varint::decode(&frame).unwrap();
    let (len, n1) = varint::decode(&frame[n0..]).unwrap();
    let hdrs = decode_literal_headers(&frame[n0 + n1..n0 + n1 + len as usize]).unwrap();
    assert_eq!(hdrs.len(), 5);
    assert!(
        hdrs.iter()
            .any(|(name, value)| name == ":path" && value == &path)
    );
}

#[test]
fn settings_advertise_the_field_section_limit_and_tolerate_receiving_it() {
    let preamble = encode_control_preamble(1);
    let (_, n0) = varint::decode(&preamble).unwrap(); // stream type
    let (_, n1) = varint::decode(&preamble[n0..]).unwrap(); // frame type
    let (len, n2) = varint::decode(&preamble[n0 + n1..]).unwrap();
    let payload = &preamble[n0 + n1 + n2..n0 + n1 + n2 + len as usize];
    let mut rest = payload;
    let mut found = None;
    while !rest.is_empty() {
        let (id, a) = varint::decode(rest).unwrap();
        let (val, b) = varint::decode(&rest[a..]).unwrap();
        rest = &rest[a + b..];
        if id == setting::MAX_FIELD_SECTION_SIZE {
            found = Some(val);
        }
    }
    assert_eq!(setting::MAX_FIELD_SECTION_SIZE, 6);
    assert_eq!(found, Some(65_536));
    // And a peer's copy of the setting parses without disturbing the rest.
    let ps = parse_settings(payload).unwrap();
    assert!(ps.webtransport && ps.h3_datagram);
}

#[test]
fn encoder_awaiting_the_peer_stays_literal_until_settings_arrive() {
    let mut enc = QpackEncoder::awaiting_peer(4096);
    let encoded = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    assert_eq!(encoded.ric, 0);
    assert!(encoded.encoder_stream.is_empty());
    assert_eq!(enc.table().insert_count(), 0);
}

#[test]
fn peer_settings_cap_the_encoder_at_the_smaller_capacity() {
    let mut enc = QpackEncoder::awaiting_peer(4096);
    enc.apply_peer_settings(1024, 16);
    assert_eq!(enc.table().max_capacity(), 1024);
    let mut enc = QpackEncoder::awaiting_peer(512);
    enc.apply_peer_settings(4096, 16);
    assert_eq!(enc.table().max_capacity(), 512);
    // A peer that advertises nothing (the RFC default) keeps us literal.
    let mut enc = QpackEncoder::awaiting_peer(4096);
    enc.apply_peer_settings(0, 16);
    let encoded = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    assert_eq!((encoded.ric, encoded.encoder_stream.len()), (0, 0));
}

#[test]
fn required_insert_count_is_encoded_against_the_peer_maximum() {
    // At 32 inserts the local 512-byte table wraps its FullRange. The
    // peer advertised 1024, whose FullRange is 64 (RFC 9204 §4.5.1.1).
    let mut enc = QpackEncoder::awaiting_peer(512);
    enc.apply_peer_settings(1024, 16);
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 1024,
        max_blocked_streams: 16,
    });
    let mut instructions = enc.set_capacity_instruction(512).unwrap();
    for i in 0..32 {
        instructions.extend(enc.insert_literal_instruction("x", &i.to_string()).unwrap());
        enc.note_peer_ici(1).unwrap();
    }
    let encoded = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    instructions.extend_from_slice(&encoded.encoder_stream);
    assert_eq!(
        feed_encoder_stream(&mut dec, &instructions).unwrap(),
        instructions.len()
    );
    let (_, n0) = varint::decode(&encoded.headers_frame).unwrap();
    let (len, n1) = varint::decode(&encoded.headers_frame[n0..]).unwrap();
    let section = &encoded.headers_frame[n0 + n1..n0 + n1 + len as usize];
    assert_eq!(encoded.ric, 37);
    assert_eq!(section[0], 38);
    let (headers, ric) = decode_field_section(section, &dec).unwrap();
    assert_eq!(ric, encoded.ric);
    assert_eq!(headers.len(), 5);
}

#[test]
fn blocked_streams_budget_limits_references_to_unacknowledged_entries() {
    let mut enc = QpackEncoder::awaiting_peer(4096);
    enc.apply_peer_settings(4096, 1);
    let first = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    assert!(first.ric > 0, "one blocked stream is allowed");
    let inserts = enc.table().insert_count();
    // The budget is spent until the peer acknowledges: literals only.
    let second = encode_connect_request_with(&mut enc, 4, "other", "/x").unwrap();
    assert_eq!(second.ric, 0);
    assert!(second.encoder_stream.is_empty());
    assert_eq!(enc.table().insert_count(), inserts);
    enc.note_peer_ici(inserts).unwrap();
    let third = encode_connect_request_with(&mut enc, 8, "localhost", "/").unwrap();
    assert!(third.ric > 0 && third.ric <= inserts);
    assert!(
        third.encoder_stream.is_empty(),
        "acknowledged entries are reused"
    );
}

#[test]
fn zero_blocked_streams_allow_only_acknowledged_references() {
    let mut enc = QpackEncoder::awaiting_peer(4096);
    enc.apply_peer_settings(4096, 0);
    let encoded = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    assert_eq!(encoded.ric, 0);
    assert_eq!(enc.table().insert_count(), 0);
}

#[test]
fn encode_connect_request_with_stays_literal_when_capacity_zero() {
    let mut enc = QpackEncoder::disabled();
    let encoded = encode_connect_request_with(&mut enc, 0, "localhost", "/").unwrap();
    assert_eq!(encoded.ric, 0);
    assert!(encoded.encoder_stream.is_empty());
    assert_eq!(
        encoded.headers_frame,
        encode_connect_request("localhost", "/")
    );
}

#[test]
fn dynamic_qpack_capacity_eviction() {
    // Capacity fits exactly one small entry (name+value+32).
    // "a"/"b" => 1+1+32 = 34 bytes.
    let mut table = DynamicTable::new(34);
    table.set_capacity(34).unwrap();
    table.insert("a".into(), "b".into()).unwrap();
    assert_eq!(table.len(), 1);
    assert_eq!(table.get_absolute(1), Some(("a", "b")));

    // Second insert of same size evicts the first.
    table.insert("c".into(), "d".into()).unwrap();
    assert_eq!(table.len(), 1);
    assert_eq!(table.get_absolute(1), None); // evicted
    assert_eq!(table.get_absolute(2), Some(("c", "d")));
    assert_eq!(table.insert_count(), 2);

    // Shrinking capacity to 0 empties the table.
    table.set_capacity(0).unwrap();
    assert!(table.is_empty());
    assert_eq!(table.size(), 0);
    assert_eq!(table.insert_count(), 2); // insert count is never decremented
}

#[test]
fn encoder_refuses_to_evict_unacked_dynamic_entries() {
    let mut enc = QpackEncoder::new(34);
    enc.set_capacity_instruction(34).unwrap();
    enc.insert_literal_instruction("a", "b").unwrap();
    assert_eq!(enc.known_received_count(), 0);
    // Second insert would need to evict abs=1 before the peer ACKs it.
    assert_eq!(
        enc.insert_literal_instruction("c", "d"),
        Err(QpackError::Invalid)
    );
    enc.note_peer_ici(1).unwrap();
    enc.insert_literal_instruction("c", "d").unwrap();
    assert_eq!(enc.table().get_absolute(1), None);
    assert_eq!(enc.table().get_absolute(2), Some(("c", "d")));
}

#[test]
fn dynamic_qpack_rejects_oob_and_empty_dynamic_index() {
    let dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    });
    // RIC=0, Base=0, Indexed dynamic relative 0 → OOB on empty table.
    let section = [0x00u8, 0x00, 0x80];
    assert_eq!(
        decode_field_section(&section, &dec),
        Err(QpackError::Invalid)
    );

    // Direct table lookup OOB / empty.
    assert!(dec.table().is_empty());
    assert_eq!(dec.table().get_absolute(1), None);
    assert_eq!(dec.table().get_relative(0, 1), None);

    // Capacity larger than SETTINGS max is abuse.
    let mut table = DynamicTable::new(100);
    assert_eq!(table.set_capacity(101), Err(QpackError::Invalid));
}

#[test]
fn dynamic_qpack_blocked_when_ric_exceeds_inserts() {
    let mut enc = QpackEncoder::new(4096);
    enc.set_capacity_instruction(4096).unwrap();
    enc.insert_literal_instruction("x", "y").unwrap();
    let section = enc.encode_indexed_newest_section().unwrap();

    // Decoder has not seen the insert yet → Blocked.
    let dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    });
    assert_eq!(
        decode_field_section(&section, &dec),
        Err(QpackError::Blocked)
    );
}

#[test]
fn connect_request_headers_roundtrip() {
    let f = encode_connect_request("example.com", "/chat");
    let (ft, n0) = varint::decode(&f).unwrap();
    assert_eq!(ft, 1);
    let rest = &f[n0..];
    let (len, n1) = varint::decode(rest).unwrap();
    let payload = &rest[n1..n1 + len as usize];
    let hdrs = decode_literal_headers(payload).unwrap();
    let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_ref());
    assert_eq!(get(":method"), Some("CONNECT"));
    assert_eq!(get(":protocol"), Some("webtransport"));
    assert_eq!(get(":authority"), Some("example.com"));
    assert_eq!(get(":path"), Some("/chat"));
    assert_eq!(get(":scheme"), Some("https"), "literal CONNECT needs HTTPS");
    assert_eq!(
        hdrs.len(),
        5,
        "literal CONNECT must have exactly five pseudo-fields"
    );
}

/// Encode a Huffman string with the 1-bit Huffman flag + N-bit length prefix.
fn huffman_string(prefix_pattern: u8, n: u8, s: &str) -> Vec<u8> {
    let mut encoded = Vec::new();
    httlib_huffman::encode(s.as_bytes(), &mut encoded).expect("huffman encode");
    let mut out = Vec::new();
    // set the Huffman bit at position (n) within the prefix byte
    let huff_bit = 1u8 << n;
    qpack_int(prefix_pattern | huff_bit, n, encoded.len() as u64, &mut out);
    out.extend_from_slice(&encoded);
    out
}

#[test]
fn decode_chromium_style_connect_request() {
    // Mirror how Chromium encodes the WebTransport Extended CONNECT with
    // Required Insert Count = 0 (static table + literal field lines only).
    let mut payload = Vec::new();
    payload.push(0x00); // Required Insert Count = 0
    payload.push(0x00); // S bit + Delta Base = 0

    // :method CONNECT -> Indexed Field Line, static table index 15.
    // 1 T(=1) index(6) -> 0xC0 | 15
    payload.push(0xC0 | 15);

    // :protocol webtransport -> Literal Field Line With Literal Name,
    // Huffman-coded name (":protocol") + Huffman-coded value ("webtransport").
    // Pattern: 0 0 1 N(=0) H nameLen(3) -> base 0x20.
    payload.extend_from_slice(&huffman_string(0x20, 3, ":protocol"));
    payload.extend_from_slice(&huffman_string(0x00, 7, "webtransport"));

    // :scheme https -> Literal Field Line With Name Reference, static index 23.
    // Pattern: 0 1 N(=0) T(=1) index(4) -> 0x50 | 7 (idx 23 needs continuation).
    let mut name_ref_scheme = Vec::new();
    qpack_int(0x50, 4, 23, &mut name_ref_scheme);
    payload.extend_from_slice(&name_ref_scheme);
    payload.extend_from_slice(&huffman_string(0x00, 7, "https"));

    // :authority example.com -> Literal Field Line With Name Reference, static index 0.
    let mut name_ref_auth = Vec::new();
    qpack_int(0x50, 4, 0, &mut name_ref_auth);
    payload.extend_from_slice(&name_ref_auth);
    payload.extend_from_slice(&huffman_string(0x00, 7, "example.com"));

    // :path /chat -> Literal Field Line With Name Reference, static index 1.
    let mut name_ref_path = Vec::new();
    qpack_int(0x50, 4, 1, &mut name_ref_path);
    payload.extend_from_slice(&name_ref_path);
    payload.extend_from_slice(&huffman_string(0x00, 7, "/chat"));

    let hdrs = decode_literal_headers(&payload).expect("decode must consume all field lines");
    let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_ref());
    assert_eq!(get(":method"), Some("CONNECT"));
    assert_eq!(get(":protocol"), Some("webtransport"));
    assert_eq!(get(":scheme"), Some("https"));
    assert_eq!(get(":authority"), Some("example.com"));
    assert_eq!(get(":path"), Some("/chat"));
    assert_eq!(
        hdrs.len(),
        5,
        "Chromium fixture must decode exactly five fields"
    );
}

#[test]
fn connect_response_status_200() {
    let f = encode_connect_response_ok();
    let (tag, n0) = varint::decode(&f).unwrap();
    assert_eq!(tag, 1);
    let rest = &f[n0..];
    let (len, n1) = varint::decode(rest).unwrap();
    let hdrs = decode_literal_headers(&rest[n1..n1 + len as usize]).unwrap();
    assert_eq!(hdrs.iter().find(|(n, _)| n == ":status").unwrap().1, "200");
}

#[test]
fn datagram_quarter_id_roundtrip() {
    let wrapped = wrap_datagram(0, b"hello");
    let (qsid, payload) = unwrap_datagram(&wrapped).unwrap();
    assert_eq!(qsid, 0);
    assert_eq!(payload, b"hello");

    let wrapped = wrap_datagram(8, b"x"); // stream 8 -> qsid 2
    assert_eq!(wrapped, [2, b'x']);
    let (qsid, _) = unwrap_datagram(&wrapped).unwrap();
    assert_eq!(qsid, 2);
}

#[test]
fn datagram_prefix_len_matches_wrap() {
    // Both raw varint boundaries and the session ids (stream ids, always a
    // multiple of 4) that straddle them once quartered.
    let cases = [
        0u64,
        63,
        64,
        16383,
        16384,
        (1 << 30) - 1,
        1 << 30,
        252,
        256,
        65532,
        65536,
        4 * ((1u64 << 30) - 1),
        4u64 << 30,
    ];
    for sid in cases {
        let expected = match sid / 4 {
            0..=63 => 1,
            64..=16383 => 2,
            16384..=1_073_741_823 => 4,
            _ => 8,
        };
        assert_eq!(datagram_prefix_len(sid), expected, "session id {sid}");
        assert_eq!(wrap_datagram(sid, &[]).len(), expected, "session id {sid}");
    }
}

#[test]
fn qpack_int_decode_rejects_overlong_varint_without_panicking() {
    // Prefix all-ones (needs continuation) followed by many 0x80
    // continuation bytes: the pre-fix code shifted by m >= 64 (UB/panic in
    // debug, wrap in release). Must return None, never panic.
    let mut buf = vec![0xffu8]; // n=8 prefix, first == max -> continue
    buf.extend(std::iter::repeat_n(0x80, 20)); // continuation bytes
    buf.push(0x7f); // final byte, high bit clear
    assert_eq!(qpack_int_decode(&buf, 8), None);
}

#[test]
fn qpack_int_decode_still_decodes_small_and_boundary_values() {
    // Single-byte value below the prefix max.
    assert_eq!(qpack_int_decode(&[5], 8), Some((5, 1)));
    // max prefix (255) + one continuation byte (0) => value 255.
    assert_eq!(qpack_int_decode(&[0xff, 0x00], 8), Some((255, 2)));
    // 255 + (1 << 0) = 256.
    assert_eq!(qpack_int_decode(&[0xff, 0x01], 8), Some((256, 2)));
}

#[test]
fn insert_with_ack_floor_refuses_oversized_and_overflow() {
    let mut table = DynamicTable::new(68);
    table.set_capacity(34).unwrap();
    table.insert("a".into(), "b".into()).unwrap();
    // Second same-size insert would evict abs=1; floor 0 refuses.
    assert_eq!(
        table.insert_with_ack_floor("c".into(), "d".into(), Some(0)),
        Err(QpackError::Invalid)
    );
    // Entry larger than capacity with floor blocking eviction.
    assert_eq!(
        table.insert_with_ack_floor("too".into(), "big-for-cap".into(), Some(0)),
        Err(QpackError::Invalid)
    );
    // Empty + oversized is an encoder error (not Ok-after-clear).
    let mut empty = DynamicTable::new(10);
    empty.set_capacity(10).unwrap();
    assert_eq!(
        empty.insert_with_ack_floor("abcdefghij".into(), "klmnopqrst".into(), None),
        Err(QpackError::Invalid)
    );
    assert!(empty.is_empty());
}

#[test]
fn decode_field_section_post_base_and_s_bit_prefix() {
    let mut enc = QpackEncoder::new(4096);
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    });
    let mut stream = enc.set_capacity_instruction(4096).unwrap();
    stream.extend(enc.insert_literal_instruction("n1", "v1").unwrap());
    stream.extend(enc.insert_literal_instruction("n2", "v2").unwrap());
    feed_encoder_stream(&mut dec, &stream).unwrap();
    assert_eq!(dec.table().insert_count(), 2);

    // RIC=2, Base=1 (S=1, delta = ric-base-1 = 0), then post-base indexed 0 → abs 2.
    let mut section = Vec::new();
    encode_field_section_prefix(2, 1, 4096, &mut section).unwrap();
    qpack_int(0x10, 4, 0, &mut section); // post-base indexed
    let (hdrs, ric) = decode_field_section(&section, &dec).unwrap();
    assert_eq!(ric, 2);
    assert_eq!(hdrs, vec![("n2".into(), "v2".into())]);

    // Post-base literal name reference + value.
    let mut section2 = Vec::new();
    encode_field_section_prefix(2, 1, 4096, &mut section2).unwrap();
    qpack_int(0x00, 3, 0, &mut section2); // post-base name ref → n2
    qpack_int(0x00, 7, 2, &mut section2); // value len 2, no huffman
    section2.extend_from_slice(b"zz");
    let (hdrs2, _) = decode_field_section(&section2, &dec).unwrap();
    assert_eq!(hdrs2, vec![("n2".into(), "zz".into())]);

    // Literal name-ref dynamic: base=2, relative 1 → abs = 2-1 = 1 → n1.
    // (Under the RFC-correct `abs = Base - rel`; relative 0 would name n2.)
    // RFC 9204 §§2.1.2 and 4.5.1. Only the first entry is referenced,
    // so RIC=1 (wire 2), Base=2 (positive delta 1), relative name index 1.
    let section3 = [0x02, 0x01, 0x41, 0x01, b'x'];
    let (hdrs3, ric3) = decode_field_section(&section3, &dec).unwrap();
    assert_eq!(
        ric3, 1,
        "relative name RIC must exclude the newer unreferenced insert"
    );
    assert_eq!(hdrs3, vec![("n1".into(), "x".into())]);
    // The identical reference must work before ordinal two even arrives.
    let early = decoder_with_inserts(1);
    assert_eq!(
        decode_field_section(&section3, &early),
        Ok((vec![("n0".into(), "x".into())], 1)),
        "base may exceed the current insertion count"
    );

    assert_eq!(encode_required_insert_count(0, 0), Some(0));
    assert_eq!(encode_required_insert_count(1, 0), None);
    assert_eq!(encode_required_insert_count(1, 31), None);
}

#[test]
fn encode_with_scratch_leaves_encoder_unchanged_on_err() {
    // The first CONNECT field needs 46 bytes. The next insertion would
    // evict it before acknowledgement, so partial changes must roll back.
    let mut enc = QpackEncoder::new(64);
    enc.set_capacity_instruction(64).unwrap();
    let before_ic = enc.table.insert_count();
    let before_cap = enc.table.max_capacity();
    assert_eq!(enc.table.capacity(), 64);
    let result = encode_connect_request_with(
        &mut enc,
        0,
        "example.com",
        "/also-a-long-path-that-cannot-fit",
    );
    assert!(
        matches!(result, Err(QpackError::Invalid)),
        "expected protected entry eviction failure under tiny capacity"
    );
    assert_eq!(enc.table.insert_count(), before_ic);
    assert_eq!(enc.table.max_capacity(), before_cap);
    assert_eq!(
        enc.table.capacity(),
        64,
        "failed staging must preserve active capacity"
    );
    assert_eq!(
        enc.table.size(),
        0,
        "failed staging must leave no table charges"
    );
    assert_eq!(enc.outstanding_sections(), 0);
}

/// RFC 9204 Appendix B — the normative encode/decode examples, driven byte
/// for byte through the real encoder-stream and field-section decoders.
///
/// These vectors come from a *real RFC encoder*: the absolute indexes on the
/// wire assume the RFC's from-0 numbering, and the field sections mix
/// relative, post-base, and static references. They only decode to the RFC's
/// annotated header values if relative indexing resolves `abs = Base - rel`
/// (this table is 1-based, so the RFC's `Base - rel - 1` loses its `- 1`).
/// Under the previous off-by-one (`Base - rel - 1`) the B.4 §Stream 8 lines
/// resolve one entry too old — its `:authority` line decodes as
/// `custom-key=custom-value` — so this is a genuine discriminator, not a
/// symmetric round-trip. Advertised capacity is 220, per the examples.
#[test]
fn rfc9204_appendix_b_vectors() {
    // B.1 — Literal Field Line with Name Reference (static only, no table).
    // 0000 | RIC=0, Base=0 ; 51 0b "/index.html" | static idx 1 (:path).
    let mut b1 = vec![0x00, 0x00, 0x51, 0x0b];
    b1.extend_from_slice(b"/index.html");
    assert_eq!(
        decode_literal_headers(&b1).unwrap(),
        vec![(":path".into(), "/index.html".into())]
    );

    // Decoder with the advertised 220-byte capacity from the examples.
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 220,
        max_blocked_streams: 16,
    });

    // B.2 — Encoder stream: Set Capacity=220, then two Insert With Name
    // Reference (static idx 0 :authority, idx 1 :path).
    let mut enc_stream = vec![0x3f, 0xbd, 0x01, 0xc0, 0x0f];
    enc_stream.extend_from_slice(b"www.example.com");
    enc_stream.extend_from_slice(&[0xc1, 0x0c]);
    enc_stream.extend_from_slice(b"/sample/path");
    assert_eq!(
        feed_encoder_stream(&mut dec, &enc_stream).unwrap(),
        enc_stream.len()
    );
    assert_eq!(dec.table().insert_count(), 2);
    // RFC abs 0/1 → this table's 1-based abs 1/2.
    assert_eq!(
        dec.table().get_absolute(1),
        Some((":authority", "www.example.com"))
    );
    assert_eq!(dec.table().get_absolute(2), Some((":path", "/sample/path")));
    assert_eq!(dec.table().size(), 106);

    // B.2 — Stream 4 field section: RIC=2, Base=0, two post-base indexed
    // lines (post 0 → abs 1, post 1 → abs 2). Exercises post-base indexing.
    let b2_section = [0x03, 0x81, 0x10, 0x11];
    let (b2_hdrs, b2_ric) = decode_field_section(&b2_section, &dec).unwrap();
    assert_eq!(b2_ric, 2);
    assert_eq!(
        b2_hdrs,
        vec![
            (":authority".into(), "www.example.com".into()),
            (":path".into(), "/sample/path".into()),
        ]
    );

    // B.3 — Encoder stream: Insert With Literal Name (custom-key=custom-value).
    let mut b3_stream = vec![0x4a];
    b3_stream.extend_from_slice(b"custom-key");
    b3_stream.push(0x0c);
    b3_stream.extend_from_slice(b"custom-value");
    assert_eq!(
        feed_encoder_stream(&mut dec, &b3_stream).unwrap(),
        b3_stream.len()
    );
    assert_eq!(dec.table().insert_count(), 3);
    assert_eq!(
        dec.table().get_absolute(3),
        Some(("custom-key", "custom-value"))
    );
    assert_eq!(dec.table().size(), 160);

    // B.4 — Encoder stream: Duplicate (relative index 2 → abs 0 → :authority).
    assert_eq!(feed_encoder_stream(&mut dec, &[0x02]).unwrap(), 1);
    assert_eq!(dec.table().insert_count(), 4);
    assert_eq!(
        dec.table().get_absolute(4),
        Some((":authority", "www.example.com"))
    );
    assert_eq!(dec.table().size(), 217);

    // B.4 — Stream 8 field section: RIC=4, Base=4. Dynamic relative 0 → abs 4
    // (:authority), static idx 1 (:path=/), dynamic relative 1 → abs 3
    // (custom-key). THE discriminator: the off-by-one decodes line 1 as
    // custom-key=custom-value and line 3 as :path=/sample/path.
    let b4_section = [0x05, 0x00, 0x80, 0xc1, 0x81];
    let (b4_hdrs, b4_ric) = decode_field_section(&b4_section, &dec).unwrap();
    assert_eq!(b4_ric, 4);
    assert_eq!(
        b4_hdrs,
        vec![
            (":authority".into(), "www.example.com".into()),
            (":path".into(), "/".into()),
            ("custom-key".into(), "custom-value".into()),
        ]
    );

    // B.5 — Encoder stream: Insert With Name Reference (dynamic relative 1 →
    // abs 2 custom-key), value custom-value2. Overflows 220 → evicts abs 1.
    let mut b5_stream = vec![0x81, 0x0d];
    b5_stream.extend_from_slice(b"custom-value2");
    assert_eq!(
        feed_encoder_stream(&mut dec, &b5_stream).unwrap(),
        b5_stream.len()
    );
    assert_eq!(dec.table().insert_count(), 5);
    assert_eq!(dec.table().get_absolute(1), None); // oldest evicted
    assert_eq!(dec.table().get_absolute(2), Some((":path", "/sample/path")));
    assert_eq!(
        dec.table().get_absolute(5),
        Some(("custom-key", "custom-value2"))
    );
    assert_eq!(dec.table().size(), 215);
}

/// wasm encode → wasm decode still round-trips after moving the emitted Base
/// to the RFC value (insert_count, not insert_count + 1). Also asserts the
/// field-section prefix now carries Delta Base = 0 (Base == RIC), the base a
/// conforming RFC peer emits when every reference is a relative index.
#[test]
fn wasm_dynamic_qpack_roundtrip_after_rfc_base() {
    let mut enc = QpackEncoder::new(4096);
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 16,
    });

    let encoded = encode_connect_request_with(&mut enc, 0, "example.com", "/chat").unwrap();
    let n = feed_encoder_stream(&mut dec, &encoded.encoder_stream).unwrap();
    assert_eq!(n, encoded.encoder_stream.len());

    // Strip the H3 HEADERS frame wrapper.
    let (ft, n0) = varint::decode(&encoded.headers_frame).unwrap();
    assert_eq!(ft, 1);
    let rest = &encoded.headers_frame[n0..];
    let (len, n1) = varint::decode(rest).unwrap();
    let section = &rest[n1..n1 + len as usize];

    // Prefix: encoded RIC then Delta Base. S=0 and Delta Base=0 ⇔ Base=RIC.
    let (_enc_ric, nr) = qpack_int_decode(section, 8).unwrap();
    let (delta_base, _nb) = qpack_int_decode(&section[nr..], 7).unwrap();
    assert_eq!(section[nr] & 0x80, 0, "S bit must be 0 (Base >= RIC)");
    assert_eq!(delta_base, 0, "Base must equal RIC (insert_count)");

    let (hdrs, ric) = decode_field_section(section, &dec).unwrap();
    assert_eq!(ric, encoded.ric);
    assert_eq!(ric, dec.table().insert_count());
    let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_ref());
    assert_eq!(get(":method"), Some("CONNECT"));
    assert_eq!(get(":protocol"), Some("webtransport"));
    assert_eq!(get(":authority"), Some("example.com"));
    assert_eq!(get(":path"), Some("/chat"));
    assert_eq!(get(":scheme"), Some("https"), "dynamic CONNECT needs HTTPS");
    assert_eq!(
        hdrs.len(),
        5,
        "dynamic CONNECT must have exactly five pseudo-fields"
    );
    assert!(ric > 0, "dynamic CONNECT must actually index fields");
}

/// RFC 9204 §4.5.1.1 — the Required Insert Count is encoded modulo
/// `2 * MaxEntries`, so the decoder has to unwrap values that land above
/// the current maximum and reject those outside the representable window.
#[test]
fn required_insert_count_unwraps_within_the_window_and_rejects_outside_it() {
    // max_capacity 64 ⇒ MaxEntries 2, FullRange 4.
    let cap = 64;

    // 8 inserts ⇒ MaxValue 10, MaxWrapped 8. Encoded 4 is RIC 7 wrapped.
    assert_eq!(encode_required_insert_count(7, cap), Some(4));
    assert_eq!(decode_required_insert_count(4, cap, 8), Ok(7));

    // RFC 9204 §4.5.1.1 rejects 6 above FullRange (4) before unwrapping.
    assert_eq!(
        decode_required_insert_count(6, cap, 8),
        Err(QpackError::Invalid)
    );

    // With no inserts, encoded 1 unwraps to 0 — an encoded RIC of 0 is
    // spelled as the literal 0, so a non-zero encoding must never mean it.
    assert_eq!(
        decode_required_insert_count(1, cap, 0),
        Err(QpackError::Invalid)
    );

    // A zero encoding stays a literal-only section.
    assert_eq!(decode_required_insert_count(0, cap, 8), Ok(0));
}

fn decoder_instructions(data: &[u8]) -> Result<(usize, Vec<DecoderInstruction>), QpackError> {
    let mut instructions = Vec::new();
    let consumed = feed_decoder_stream(data, |instruction| {
        instructions.push(instruction);
        Ok(())
    })?;
    Ok((consumed, instructions))
}

#[test]
fn decoder_stream_leaves_truncated_instructions_unconsumed() {
    use DecoderInstruction::*;
    for prefix in [0xff, 0x7f, 0x3f] {
        assert_eq!(decoder_instructions(&[prefix]), Ok((0, vec![])));
    }
    let mut instructions = encode_section_acknowledgement(84);
    instructions.extend(encode_stream_cancellation(348));
    instructions.extend(encode_insert_count_increment(2));
    let end = instructions.len();
    instructions.push(0x3f);
    assert_eq!(
        decoder_instructions(&instructions),
        Ok((
            end,
            vec![
                SectionAcknowledgement(84),
                StreamCancellation(348),
                InsertCountIncrement(2)
            ]
        ))
    );
}

/// RFC 9204 §3.2.2 — the encoder must not evict entries the peer has not
/// acknowledged, and once acked the evicted absolute index stops resolving.
#[test]
fn encoder_evicts_only_acknowledged_entries_and_drops_their_indexes() {
    // Three 34-byte entries do not fit in 96 bytes; the third needs an evict.
    let mut enc = QpackEncoder::new(96);
    enc.set_capacity_instruction(96).expect("capacity");
    assert_eq!(enc.table().capacity(), 96);
    enc.insert_literal_instruction("a", "1").expect("first");
    enc.insert_literal_instruction("b", "2").expect("second");

    assert_eq!(
        enc.insert_literal_instruction("c", "3"),
        Err(QpackError::Invalid),
        "evicting an unacknowledged entry would desync the peer"
    );
    assert_eq!(enc.known_received_count(), 0);

    enc.note_section_ack(2);
    assert_eq!(enc.known_received_count(), 2);
    enc.insert_literal_instruction("c", "3").expect("after ack");

    assert!(
        enc.table().get_absolute(1).is_none(),
        "the evicted entry must stop resolving"
    );
    assert_eq!(enc.table().get_absolute(2), Some(("b", "2")));

    // Lookup skips the evicted index and matches on name *and* value.
    assert_eq!(enc.find_absolute("b", "2"), Some(2));
    assert_eq!(
        enc.find_absolute("b", "9"),
        None,
        "a same-name different-value entry is not a hit"
    );
    assert_eq!(enc.find_absolute("zzz", "1"), None);
    assert_eq!(
        enc.find_absolute("zzz", "2"),
        None,
        "a live value under another name must miss"
    );
    assert_eq!(
        enc.find_absolute("a", "1"),
        None,
        "evicted name and value must miss"
    );
}

/// An encoder with nothing inserted has no newest entry to reference, so it
/// must fall back to literals instead of emitting a dangling index.
#[test]
fn indexed_newest_section_is_none_before_any_insert() {
    assert!(
        QpackEncoder::disabled()
            .encode_indexed_newest_section()
            .is_none()
    );
    assert!(
        QpackEncoder::new(4096)
            .encode_indexed_newest_section()
            .is_none()
    );
}

/// The decoder table is bounded by our advertised SETTINGS capacity, and
/// the acknowledged-insert counter tracks what we told the peer.
#[test]
fn decoder_table_capacity_is_bounded_by_advertised_settings() {
    let mut dec = QpackDecoder::new(&QpackLocalSettings {
        max_table_capacity: 4096,
        max_blocked_streams: 2,
    });
    assert_eq!(dec.known_received_count(), 0);
    dec.table_mut().set_capacity(128).unwrap();
    dec.table_mut().insert("x".into(), "1".into()).unwrap();
    dec.table_mut().insert("x".into(), "2".into()).unwrap();
    dec.note_insert_count_increment(2);
    assert_eq!(dec.known_received_count(), 2);

    dec.table_mut().set_capacity(64).expect("within advertised");
    assert_eq!(dec.table().capacity(), 64);
    assert_eq!(
        dec.table_mut().set_capacity(8192),
        Err(QpackError::Invalid),
        "capacity above SETTINGS_QPACK_MAX_TABLE_CAPACITY must be refused"
    );
}

/// RFC 9204 §4.5.1.1 vectors: capacity 64 gives MaxEntries 2 and FullRange 4.
#[test]
fn required_insert_count_follows_the_rfc_algorithm() {
    let cap = 64;
    // 8 inserts: MaxValue 10, MaxWrapped 8.
    for (encoded, expected) in [(1, 8), (2, 9), (3, 10), (4, 7)] {
        assert_eq!(
            decode_required_insert_count(encoded, cap, 8),
            Ok(expected),
            "encoded {encoded}"
        );
    }
    // Encoded above FullRange is an error even when the sum would fit.
    assert_eq!(
        decode_required_insert_count(6, cap, 8),
        Err(QpackError::Invalid)
    );
    // The old check let this through as Ok(1).
    assert_eq!(
        decode_required_insert_count(6, 64, 1),
        Err(QpackError::Invalid)
    );
    // Zero stays zero; a non-zero encoding that unwraps to zero is invalid.
    assert_eq!(decode_required_insert_count(0, cap, 8), Ok(0));
    assert_eq!(
        decode_required_insert_count(1, cap, 0),
        Err(QpackError::Invalid)
    );
    // No table at all: nothing but a zero encoding is representable.
    assert_eq!(decode_required_insert_count(0, 0, 0), Ok(0));
    assert_eq!(
        decode_required_insert_count(1, 0, 0),
        Err(QpackError::Invalid)
    );
    // Extreme inputs never overflow.
    assert!(decode_required_insert_count(u64::MAX, cap, u64::MAX).is_err());
    assert!(decode_required_insert_count(1, usize::MAX, u64::MAX).is_err());
}

/// An insert that has not arrived yet is a legitimate reference: the
/// decoder must report it as blocked, not as a malformed section.
#[test]
fn required_insert_count_just_beyond_received_inserts_is_decodable() {
    // Capacity 4096: MaxEntries 128, FullRange 256; 130 inserts received.
    let cap = 4096;
    assert_eq!(encode_required_insert_count(131, cap), Some(132));
    assert_eq!(decode_required_insert_count(132, cap, 130), Ok(131));
    assert_eq!(encode_required_insert_count(130, cap), Some(131));
    assert_eq!(decode_required_insert_count(131, cap, 130), Ok(130));
    // The window is (total - MaxEntries, total + MaxEntries].
    assert_eq!(decode_required_insert_count(1, cap, 130), Ok(256));
    assert_eq!(decode_required_insert_count(3, cap, 130), Ok(258));
}

#[test]
fn required_insert_count_round_trips_across_the_valid_window() {
    for max_entries in 1u64..=12 {
        let cap = (max_entries * 32) as usize;
        for total in 0u64..=40 {
            // Exactly FullRange values are unambiguous: (total - MaxEntries, total + MaxEntries].
            let low = (total.saturating_sub(max_entries) + 1).max(1);
            for ric in low..=total + max_entries {
                let encoded = encode_required_insert_count(ric, cap).unwrap();
                assert_eq!(
                    decode_required_insert_count(encoded, cap, total),
                    Ok(ric),
                    "max_entries {max_entries} total {total} ric {ric}"
                );
            }
        }
    }
}

fn decoder_with_inserts(count: u64) -> QpackDecoder {
    let mut dec = qpack_test_decoder();
    dec.table_mut().set_capacity(4096).unwrap();
    for i in 0..count {
        dec.table_mut()
            .insert(format!("n{i}"), "v".to_string())
            .unwrap();
    }
    dec
}

#[test]
fn field_section_referencing_a_future_insert_is_blocked_not_invalid() {
    let dec = decoder_with_inserts(130);
    // RIC 131 encodes as 132; Base = RIC; 0x80 references that future entry.
    assert_eq!(
        decode_field_section(&[132, 0x00, 0x80], &dec),
        Err(QpackError::Blocked)
    );
    // RIC 130 (all received) resolves; relative index 0 is the newest insert.
    let (fields, ric) = decode_field_section(&[131, 0x00, 0x80], &dec).unwrap();
    assert_eq!(ric, 130);
    assert_eq!(fields, vec![("n129".into(), "v".into())]);
    // An encoding above FullRange is malformed.
    assert_eq!(
        decode_field_section(&[0xff, 0x02, 0x00, 0x80], &dec),
        Err(QpackError::Invalid)
    );
}

#[test]
fn field_section_cannot_reference_entries_beyond_its_required_insert_count() {
    let dec = decoder_with_inserts(2);
    // RIC 1 (encoded 2), Base 2: relative 0 is absolute 2 > RIC.
    assert_eq!(
        decode_field_section(&[2, 0x01, 0x80], &dec),
        Err(QpackError::Invalid)
    );
    // RIC 1, Base 1 (S=0, delta 0): post-base index 0 is absolute 2 > RIC.
    assert_eq!(
        decode_field_section(&[2, 0x00, 0x10], &dec),
        Err(QpackError::Invalid)
    );
    // Post-base name reference is bounded the same way (0000 N index(3)).
    assert_eq!(
        decode_field_section(&[2, 0x00, 0x00, 0x00], &dec),
        Err(QpackError::Invalid)
    );
    // Within bounds: RIC 1, Base 1, relative 0 is absolute 1.
    let (fields, ric) = decode_field_section(&[2, 0x00, 0x80], &dec).unwrap();
    assert_eq!(ric, 1);
    assert_eq!(fields, vec![("n0".into(), "v".into())]);
    // RIC 2, Base 1 (S=1 delta 0 => base = ric - 1), post-base 0 is absolute 2.
    let (fields, _) = decode_field_section(&[3, 0x80, 0x10], &dec).unwrap();
    assert_eq!(fields, vec![("n1".into(), "v".into())]);
}

fn string_literal(huffman: bool, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(
        if huffman { 0x80 } else { 0 },
        7,
        bytes.len() as u64,
        &mut out,
    );
    out.extend_from_slice(bytes);
    out
}

fn huffman_bytes(plain: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    httlib_huffman::encode(plain, &mut out).unwrap();
    out
}

fn insert_literal_name_wire(name: &[u8], name_huffman: bool, value: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(
        if name_huffman { 0x60 } else { 0x40 },
        5,
        name.len() as u64,
        &mut out,
    );
    out.extend_from_slice(name);
    out.extend(value);
    out
}

fn insert_name_ref_wire(static_table: bool, index: u64, value: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    qpack_int(if static_table { 0xc0 } else { 0x80 }, 6, index, &mut out);
    out.extend(value);
    out
}

/// Bytes that start an integer at `first` (prefix all ones) and then keep
/// asking for more than a u64 can hold.
fn overlong_int(first: u8) -> Vec<u8> {
    let mut out = vec![first];
    out.extend(std::iter::repeat_n(0x80, 12));
    out
}

#[test]
fn invalid_value_bytes_on_the_encoder_stream_are_errors() {
    // 0xff x4 spells the EOS symbol: not valid Huffman.
    let bad_huffman = string_literal(true, &[0xff, 0xff, 0xff, 0xff]);
    let bad_utf8 = string_literal(false, &[0xff, 0xfe]);
    for value in [bad_huffman, bad_utf8] {
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        let wire = insert_name_ref_wire(true, 1, value.clone());
        assert_eq!(
            feed_encoder_stream(&mut dec, &wire),
            Err(QpackError::Invalid)
        );
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        let wire = insert_literal_name_wire(b"a", false, value.clone());
        assert_eq!(
            feed_encoder_stream(&mut dec, &wire),
            Err(QpackError::Invalid)
        );
        // Keep the dynamic-name control independent of prior parser failures.
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        dec.table_mut().insert("x".into(), "y".into()).unwrap();
        let valid = insert_name_ref_wire(false, 0, string_literal(false, b"valid"));
        let mut control = qpack_test_decoder();
        control.table_mut().set_capacity(4096).unwrap();
        control.table_mut().insert("x".into(), "y".into()).unwrap();
        assert_eq!(feed_encoder_stream(&mut control, &valid), Ok(valid.len()));
        assert_eq!(
            control.table().get_absolute(2),
            Some(("x", "valid")),
            "dynamic-name control must insert the value"
        );
        let wire = insert_name_ref_wire(false, 0, value);
        assert_eq!(
            feed_encoder_stream(&mut dec, &wire),
            Err(QpackError::Invalid),
            "dynamic-name insert must reject an invalid value"
        );
        assert_eq!(
            dec.table().insert_count(),
            1,
            "invalid dynamic value must not commit an insert"
        );
    }
    // An invalid name was already an error and stays one.
    let mut dec = qpack_test_decoder();
    dec.table_mut().set_capacity(4096).unwrap();
    let wire =
        insert_literal_name_wire(&[0xff, 0xff, 0xff, 0xff], true, string_literal(false, b"v"));
    assert_eq!(
        feed_encoder_stream(&mut dec, &wire),
        Err(QpackError::Invalid)
    );
}

#[test]
fn overflowing_integers_are_invalid_not_incomplete() {
    // The tenth byte sits at shift 63 and may only carry one bit.
    let mut high_bits = vec![0x3f];
    high_bits.extend(std::iter::repeat_n(0xff, 9));
    high_bits.push(0x7f);
    assert_eq!(qpack_int_parse(&high_bits, 6), Err(QpackError::Invalid));
    assert_eq!(qpack_int_decode(&high_bits, 6), None);
    // Endless continuation bytes never become "incomplete".
    assert_eq!(
        qpack_int_parse(&overlong_int(0x3f), 6),
        Err(QpackError::Invalid)
    );
    // A genuinely short continuation run is incomplete.
    assert_eq!(qpack_int_parse(&[0x3f, 0x80, 0x80], 6), Ok(None));
    assert_eq!(qpack_int_parse(&[], 6), Ok(None));
    // The largest representable value still decodes.
    let mut max = Vec::new();
    qpack_int(0x00, 6, u64::MAX, &mut max);
    assert_eq!(qpack_int_parse(&max, 6), Ok(Some((u64::MAX, max.len()))));
}

#[test]
fn overlong_integers_on_the_encoder_stream_are_errors() {
    // Set Capacity, Duplicate, Name Reference index, Literal Name length,
    // and the value length of both insert forms.
    let mut cases = vec![
        overlong_int(0x3f),
        overlong_int(0x1f),
        overlong_int(0xff),
        overlong_int(0x5f),
    ];
    let mut value_len = vec![0xc1];
    value_len.extend(overlong_int(0x7f));
    cases.push(value_len);
    let mut literal_value_len = vec![0x41, b'a'];
    literal_value_len.extend(overlong_int(0x7f));
    cases.push(literal_value_len);
    for wire in cases {
        let mut dec = qpack_test_decoder();
        assert_eq!(
            feed_encoder_stream(&mut dec, &wire),
            Err(QpackError::Invalid),
            "{wire:02x?}"
        );
    }
}

#[test]
fn overlong_integers_on_the_decoder_stream_are_errors() {
    for first in [0xff, 0x7f, 0x3f] {
        assert_eq!(
            decoder_instructions(&overlong_int(first)),
            Err(QpackError::Invalid),
            "{first:#x}"
        );
    }
    // A complete instruction ahead of the bad one does not hide it.
    let mut wire = vec![0x81];
    wire.extend(overlong_int(0x3f));
    assert_eq!(decoder_instructions(&wire), Err(QpackError::Invalid));
}

#[test]
fn zero_insert_count_increment_is_a_decoder_stream_error() {
    // RFC 9204 §4.4.3: an increment of zero is a connection error.
    assert_eq!(decoder_instructions(&[0x00]), Err(QpackError::Invalid));
    assert_eq!(
        decoder_instructions(&[0x81, 0x00]),
        Err(QpackError::Invalid)
    );
    assert_eq!(
        decoder_instructions(&[0x01]).unwrap(),
        (1, vec![DecoderInstruction::InsertCountIncrement(1)])
    );
}

fn table_snapshot(dec: &QpackDecoder) -> (u64, usize, Vec<(String, String)>) {
    let t = dec.table();
    let entries = (1..=t.insert_count())
        .filter_map(|abs| t.get_absolute(abs))
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect();
    (t.insert_count(), t.capacity(), entries)
}

/// A name reference that resolves to nothing is refused on the first call,
/// even while its value is still incomplete: the index check does not wait
/// for the value bytes.
#[test]
fn an_invalid_name_reference_errors_before_its_value_completes() {
    for (static_table, index) in [(true, 200), (false, 0), (false, 7)] {
        let mut dec = qpack_test_decoder();
        dec.table_mut().set_capacity(4096).unwrap();
        let mut wire = insert_name_ref_wire(static_table, index, string_literal(false, b"value"));
        // Keep the length prefix and one value byte of five.
        wire.truncate(wire.len() - 4);
        assert_eq!(
            feed_encoder_stream(&mut dec, &wire),
            Err(QpackError::Invalid),
            "an invalid {} index {index} must fail before the value completes",
            if static_table { "static" } else { "dynamic" }
        );
    }
}

/// Every instruction type, fed one byte at a time, stays unconsumed until
/// its last byte arrives and then ends in the state a whole feed produces.
#[test]
fn valid_instructions_fed_byte_by_byte_match_a_whole_feed() {
    let mut capacity = Vec::new();
    qpack_int(0x20, 5, 4096, &mut capacity);
    let long_value = vec![b'z'; 200];
    let instructions: Vec<Vec<u8>> = vec![
        capacity,
        insert_name_ref_wire(true, 1, string_literal(false, b"/index")),
        insert_name_ref_wire(
            true,
            1,
            string_literal(true, &huffman_bytes(b"www.example.com")),
        ),
        insert_literal_name_wire(b"x-name", false, string_literal(false, b"value")),
        insert_literal_name_wire(
            &huffman_bytes(b"custom-key"),
            true,
            string_literal(true, &huffman_bytes(b"custom-value")),
        ),
        insert_literal_name_wire(b"x-long", false, string_literal(false, &long_value)),
        insert_name_ref_wire(false, 1, string_literal(false, b"dynamic-ref")),
        // Duplicate of the newest entry.
        vec![0x00],
    ];
    let whole: Vec<u8> = instructions.iter().flatten().copied().collect();
    let mut expected = qpack_test_decoder();
    assert_eq!(feed_encoder_stream(&mut expected, &whole), Ok(whole.len()));
    assert_eq!(expected.table().insert_count(), 7);

    let mut dec = qpack_test_decoder();
    for instruction in &instructions {
        let mut pending = Vec::new();
        for (i, byte) in instruction.iter().enumerate() {
            pending.push(*byte);
            let consumed = feed_encoder_stream(&mut dec, &pending).unwrap();
            if i + 1 < instruction.len() {
                assert_eq!(consumed, 0, "{instruction:02x?} prefix {}", i + 1);
            } else {
                assert_eq!(consumed, instruction.len());
            }
        }
    }
    assert_eq!(table_snapshot(&dec), table_snapshot(&expected));
}

#[test]
fn decoder_stream_instructions_fed_byte_by_byte_match_a_whole_feed() {
    let mut ack = Vec::new();
    qpack_int(0x80, 7, 1000, &mut ack);
    let mut cancel = Vec::new();
    qpack_int(0x40, 6, 1000, &mut cancel);
    let mut ici = Vec::new();
    qpack_int(0x00, 6, 1000, &mut ici);
    for (instruction, expected) in [
        (ack, DecoderInstruction::SectionAcknowledgement(1000)),
        (cancel, DecoderInstruction::StreamCancellation(1000)),
        (ici, DecoderInstruction::InsertCountIncrement(1000)),
    ] {
        let whole = decoder_instructions(&instruction).unwrap();
        assert_eq!(whole, (instruction.len(), vec![expected]));
        for cut in 1..instruction.len() {
            assert_eq!(
                decoder_instructions(&instruction[..cut]).unwrap(),
                (0, vec![])
            );
        }
    }
}

/// A large Huffman name must not be decoded again for every packet that
/// extends the still-incomplete instruction after it.
#[test]
fn incomplete_instructions_are_not_huffman_decoded() {
    let name = huffman_bytes(&vec![b'a'; 2000]);
    let value = string_literal(true, &huffman_bytes(b"value"));
    let wire = insert_literal_name_wire(&name, true, value.clone());
    let mut dec = qpack_test_decoder();
    dec.table_mut().set_capacity(4096).unwrap();
    HUFFMAN_DECODES.with(|c| c.set(0));
    // Everything except the last byte of the value, fed in packets.
    let mut sent = 0usize;
    for chunk in wire[..wire.len() - 1].chunks(97) {
        sent += chunk.len();
        assert_eq!(feed_encoder_stream(&mut dec, &wire[..sent]), Ok(0));
    }
    assert_eq!(HUFFMAN_DECODES.with(|c| c.get()), 0);
    assert_eq!(feed_encoder_stream(&mut dec, &wire), Ok(wire.len()));
    assert_eq!(
        HUFFMAN_DECODES.with(|c| c.get()),
        2,
        "name and value once each"
    );
}

#[test]
fn dynamic_table_post_base_out_of_range_and_zero_capacity_evict_cleanly() {
    let mut table = DynamicTable::new(256);
    table.set_capacity(256).expect("cap");
    table.insert("x-k0".into(), "v0".into()).expect("insert 0");
    table.insert("x-k1".into(), "v1".into()).expect("insert 1");
    assert_eq!(table.get_post_base(0, 1), Some(("x-k1", "v1")));
    assert_eq!(table.get_post_base(5, 1), None);
    assert_eq!(table.get_absolute(0), None);
    assert_eq!(table.get_absolute(99), None);
    // Shrinking to 0 capacity exercises full eviction (additional == usize::MAX).
    table.set_capacity(0).expect("zero cap");
    assert_eq!(table.get_absolute(1), None);
}

#[test]
fn outstanding_sections_bound_known_and_blocking_references_without_changing_the_encoder() {
    let mut enc = QpackEncoder::awaiting_peer(128);
    enc.apply_peer_settings(128, 1);
    let first = encode_status_response_with(&mut enc, 0, "200").unwrap();
    assert_eq!(first.ric, 1);
    enc.note_peer_ici(1).unwrap();
    assert_eq!(encoder::MAX_OUTSTANDING_SECTIONS, 128);
    for stream in 1..encoder::MAX_OUTSTANDING_SECTIONS as u64 {
        let section = encode_status_response_with(&mut enc, stream * 4, "200").unwrap();
        assert_eq!(section.ric, 1);
        assert!(section.encoder_stream.is_empty());
    }
    let next = encoder::MAX_OUTSTANDING_SECTIONS as u64 * 4;
    for stream in [0, next] {
        let section = encode_status_response_with(&mut enc, stream, "404").unwrap();
        assert_eq!(section.headers_frame, encode_status_response("404"));
        assert_eq!(section.ric, 0);
        assert!(section.encoder_stream.is_empty());
    }
    assert_eq!(
        enc.outstanding_sections(),
        encoder::MAX_OUTSTANDING_SECTIONS
    );
    assert_eq!(enc.table().insert_count(), 1);
    enc.apply_decoder_instruction(DecoderInstruction::SectionAcknowledgement(0))
        .unwrap();
    assert_eq!(
        enc.outstanding_sections(),
        127,
        "one ACK frees one tracking slot"
    );
    let next = encode_status_response_with(&mut enc, next, "404").unwrap();
    assert_eq!(next.ric, 2);
    assert_eq!(
        enc.outstanding_sections(),
        encoder::MAX_OUTSTANDING_SECTIONS
    );
}

#[test]
fn cancel_frees_a_blocked_stream_without_acknowledging_its_inserts() {
    let mut enc = QpackEncoder::awaiting_peer(128);
    enc.apply_peer_settings(128, 1);
    let first = encode_status_response_with(&mut enc, 4, "200").unwrap();
    assert_eq!(first.ric, 1);
    assert_eq!(
        encode_status_response_with(&mut enc, 4, "404").unwrap().ric,
        0
    );
    assert_eq!(
        encode_status_response_with(&mut enc, 8, "200").unwrap().ric,
        0
    );
    feed_decoder_stream(&encode_stream_cancellation(4), |ins| {
        enc.apply_decoder_instruction(ins)
    })
    .unwrap();
    assert_eq!(enc.outstanding_sections(), 0);
    assert_eq!(enc.known_received_count(), 0);
    let retry = encode_status_response_with(&mut enc, 8, "200").unwrap();
    assert_eq!(retry.ric, 1);
    assert!(
        retry.encoder_stream.is_empty(),
        "the original insertion stays in the table"
    );
    feed_decoder_stream(&encode_section_acknowledgement(8), |ins| {
        enc.apply_decoder_instruction(ins)
    })
    .unwrap();
    assert_eq!(enc.known_received_count(), 1);
    assert_eq!(enc.outstanding_sections(), 0);
}

#[test]
fn inserts_stay_pinned_until_all_referencing_sections_are_retired() {
    let mut enc = QpackEncoder::new(64); // room for one :status field
    let first = encode_status_response_with(&mut enc, 0, "200").unwrap();
    enc.note_peer_ici(first.ric).unwrap();
    assert_eq!(
        encode_status_response_with(&mut enc, 4, "200").unwrap().ric,
        1
    );
    enc.apply_decoder_instruction(DecoderInstruction::SectionAcknowledgement(0))
        .unwrap();
    assert!(encode_status_response_with(&mut enc, 8, "404").is_err());
    assert_eq!(enc.table().get_absolute(1), Some((":status", "200")));
    enc.apply_decoder_instruction(DecoderInstruction::StreamCancellation(4))
        .unwrap();
    assert_eq!(
        encode_status_response_with(&mut enc, 8, "404").unwrap().ric,
        2
    );
    assert_eq!(enc.table().get_absolute(1), None);
}

#[test]
fn an_acknowledgement_precedes_a_following_increment_in_the_same_read() {
    let mut enc = QpackEncoder::new(128);
    encode_status_response_with(&mut enc, 0, "200").unwrap();
    encode_status_response_with(&mut enc, 4, "404").unwrap();
    let mut instructions = encode_section_acknowledgement(0);
    instructions.extend(encode_insert_count_increment(1));
    feed_decoder_stream(&instructions, |ins| enc.apply_decoder_instruction(ins)).unwrap();
    assert_eq!(enc.known_received_count(), 2);
    assert_eq!(enc.outstanding_sections(), 1);
    assert!(
        enc.pending_sections.contains_key(&4),
        "ICI must leave stream four tracked"
    );
}

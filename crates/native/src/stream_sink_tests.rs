#![expect(
    unsafe_code,
    reason = "tests play the JS consumer over the shared-memory ring through raw pointers and init rings over their own buffers; each block is one documented operation"
)]
use super::*;

/// Aligned test buffer standing in for a SAB backing store.
struct TestBuffer(Vec<u64>);

impl TestBuffer {
    fn new(data_capacity: u32) -> Self {
        Self(vec![0u64; (DATA_OFFSET + data_capacity as usize) / 8])
    }
    fn base(&mut self) -> *mut u8 {
        self.0.as_mut_ptr() as *mut u8
    }
    fn len(&self) -> usize {
        self.0.len() * 8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RefRecord {
    kind: u8,
    timestamp_ns: u64,
    stream_offset: u64,
    payload: Vec<u8>,
    aux: u32,
}

/// Reference consumer: the Rust twin of the worker-side SinkReader,
/// used to prove FIFO byte-exactness against the producer.
struct RefConsumer {
    base: *mut u8,
    data_capacity: u32,
}

impl RefConsumer {
    fn new(base: *mut u8, data_capacity: u32) -> Self {
        Self {
            base,
            data_capacity,
        }
    }
    fn at(&self, off: usize) -> *mut u8 {
        // SAFETY: every offset the consumer reads lies inside the buffer behind `base`.
        unsafe { self.base.add(off) }
    }
    fn atomic_u32(&self, off: usize) -> &AtomicU32 {
        // SAFETY: header words are 4-aligned in the 8-aligned buffer and only accessed atomically.
        unsafe { &*self.at(off).cast::<AtomicU32>() }
    }
    fn read_u32(&self, pos: u32, off: usize) -> u32 {
        // SAFETY: the published record header lies inside the data region.
        unsafe {
            self.at(DATA_OFFSET + pos as usize + off)
                .cast::<u32>()
                .read_unaligned()
        }
    }
    fn read_u64(&self, pos: u32, off: usize) -> u64 {
        // SAFETY: the published record header lies inside the data region.
        unsafe {
            self.at(DATA_OFFSET + pos as usize + off)
                .cast::<u64>()
                .read_unaligned()
        }
    }
    fn next(&mut self) -> Option<RefRecord> {
        loop {
            let head = self.atomic_u32(OFF_HEAD).load(Ordering::Relaxed);
            let tail = self.atomic_u32(OFF_TAIL).load(Ordering::Acquire);
            if head == tail {
                return None;
            }
            let pos = head & (self.data_capacity - 1);
            let published = tail.wrapping_sub(head);
            let remaining = self.data_capacity - pos;
            assert!(
                published <= self.data_capacity && published >= 32,
                "invalid published span"
            );
            assert!(
                remaining >= 32 && pos.is_multiple_of(8),
                "invalid header position"
            );
            let rec_len = u32::from_le(self.read_u32(pos, 0));
            assert!(
                (32..=remaining.min(published)).contains(&rec_len) && rec_len.is_multiple_of(8),
                "invalid record extent"
            );
            // SAFETY: the published record header lies inside the data region.
            let kind = unsafe { self.at(DATA_OFFSET + pos as usize + 4).read() };
            if kind == RecordType::Wrap as u8 {
                assert_eq!(rec_len, remaining, "WRAP must reach the ring boundary");
                self.atomic_u32(OFF_HEAD)
                    .store(head.wrapping_add(rec_len), Ordering::Release);
                continue;
            }
            let payload_len = u32::from_le(self.read_u32(pos, 24)) as usize;
            assert!(
                payload_len <= rec_len as usize - RECORD_HEADER_BYTES,
                "payload exceeds published record"
            );
            let mut payload = vec![0u8; payload_len];
            let src = self.at(DATA_OFFSET + pos as usize + RECORD_HEADER_BYTES);
            // SAFETY: the payload lies inside the published record checked above,
            // and `payload` is a separate local of `payload_len` bytes.
            unsafe { std::ptr::copy_nonoverlapping(src, payload.as_mut_ptr(), payload_len) };
            let record = RefRecord {
                kind,
                timestamp_ns: u64::from_le(self.read_u64(pos, 8)),
                stream_offset: u64::from_le(self.read_u64(pos, 16)),
                payload,
                aux: u32::from_le(self.read_u32(pos, 28)),
            };
            self.atomic_u32(OFF_HEAD)
                .store(head.wrapping_add(rec_len), Ordering::Release);
            self.atomic_u32(OFF_HEARTBEAT)
                .fetch_add(1, Ordering::Relaxed);
            return Some(record);
        }
    }
}

#[test]
fn malformed_reference_records_fail_before_copy_or_cursor_progress() {
    // All backing allocations and published headers are real. Even the
    // oversize payload fixture fits the allocation, but not its record.
    for (kind, span, payload, expected) in [
        (6u8, 0u32, 0u32, "invalid record extent"),
        (6, 32, 0, "WRAP must reach the ring boundary"),
        (1, 40, 9, "payload exceeds published record"),
        (1, 48, 0, "invalid record extent"),
    ] {
        let mut buffer = TestBuffer::new(1024);
        let record = DATA_OFFSET / 8;
        buffer.0[record] = u64::from_le_bytes([span as u8, 0, 0, 0, kind, 0, 0, 0]).to_le();
        buffer.0[record + 3] = u64::from(payload).to_le();
        let mut reader = RefConsumer::new(buffer.base(), 1024);
        reader.atomic_u32(OFF_TAIL).store(40, Ordering::Release);
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reader.next()))
            .expect_err("invalid record accepted");
        let text = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .unwrap();
        assert!(text.contains(expected), "wrong record diagnostic {text}");
        assert_eq!(reader.atomic_u32(OFF_HEAD).load(Ordering::Acquire), 0);
    }
}

/// Deterministic xorshift so fuzz loops are reproducible.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn patterned(seq: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((seq as usize).wrapping_add(i) % 251) as u8)
        .collect()
}

#[test]
fn init_validates_geometry() {
    let mut buffer = TestBuffer::new(1024);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` covers `len` bytes, outlives every ring below and has no
    // other producer; a refused init writes nothing.
    assert!(unsafe { SinkRing::init(base, len, 1000, 0, OverflowMode::Block) }.is_err());
    // SAFETY: as above.
    assert!(unsafe { SinkRing::init(base, len, 512, 0, OverflowMode::Block) }.is_err());
    // SAFETY: as above; 100 bytes is less than the buffer.
    assert!(unsafe { SinkRing::init(base, 100, 1024, 0, OverflowMode::Block) }.is_err());
    // SAFETY: as above.
    let ring = unsafe { SinkRing::init(base, len, 1024, FLAG_FRAMING, OverflowMode::Block) };
    assert_eq!(ring.unwrap().state(), STATE_ACTIVE);
    let consumer = RefConsumer::new(base, 1024);
    assert_eq!(
        consumer.atomic_u32(OFF_MAGIC).load(Ordering::Relaxed),
        MAGIC
    );
    assert_eq!(
        consumer.atomic_u32(OFF_VERSION).load(Ordering::Relaxed),
        LAYOUT_VERSION
    );
    assert_eq!(
        consumer.atomic_u32(OFF_FLAGS).load(Ordering::Relaxed),
        FLAG_FRAMING
    );
}

#[test]
fn round_trip_preserves_records_exactly() {
    let mut buffer = TestBuffer::new(4096);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let mut ring = unsafe { SinkRing::init(base, len, 4096, 0, OverflowMode::Block).unwrap() };
    let mut consumer = RefConsumer::new(base, 4096);
    let payloads = [3usize, 0, 17, 256, 800];
    for (i, plen) in payloads.iter().enumerate() {
        let payload = patterned(i as u64, *plen);
        assert_eq!(
            ring.push(RecordType::Data, 1000 + i as u64, 10 * i as u64, &payload),
            PushOutcome::Written
        );
    }
    assert!(ring.push_terminal(RecordType::Eof, 9999, 1076, &[], 0));
    for (i, plen) in payloads.iter().enumerate() {
        let record = consumer.next().expect("record present");
        assert_eq!(record.kind, RecordType::Data as u8);
        assert_eq!(record.timestamp_ns, 1000 + i as u64);
        assert_eq!(record.stream_offset, 10 * i as u64);
        assert_eq!(record.payload, patterned(i as u64, *plen));
    }
    let eof = consumer.next().expect("terminal present");
    assert_eq!(eof.kind, RecordType::Eof as u8);
    assert_eq!(eof.stream_offset, 1076);
    assert!(consumer.next().is_none());
}

#[test]
fn fuzz_wraparound_fifo_integrity() {
    let cap: u32 = 4096;
    let mut buffer = TestBuffer::new(cap);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let mut ring = unsafe { SinkRing::init(base, len, cap, 0, OverflowMode::Block).unwrap() };
    let mut consumer = RefConsumer::new(base, cap);
    let mut rng = Rng(0x5744_2026);
    let mut expected = std::collections::VecDeque::new();
    let mut next_seq: u64 = 0;
    let mut expect_seq: u64 = 0;
    let mut offset: u64 = 0;
    for _ in 0..200_000 {
        if rng.next().is_multiple_of(2) {
            let plen = rng.below(max_payload_bytes(cap) + 1);
            let payload = patterned(next_seq, plen);
            match ring.push(RecordType::Data, next_seq, offset, &payload) {
                PushOutcome::Written => {
                    expected.push_back(RefRecord {
                        kind: RecordType::Data as u8,
                        timestamp_ns: next_seq,
                        stream_offset: offset,
                        payload,
                        aux: 0,
                    });
                    next_seq += 1;
                    offset += plen as u64;
                }
                PushOutcome::WouldBlock => {
                    let record = consumer.next().expect("full ring must have records");
                    assert_eq!(record.timestamp_ns, expect_seq);
                    assert_eq!(record, expected.pop_front().unwrap());
                    expect_seq += 1;
                }
                PushOutcome::Dropped => unreachable!("block mode never drops"),
                PushOutcome::Oversized { .. } => unreachable!("payloads stay within the cap"),
            }
        } else if let Some(record) = consumer.next() {
            assert_eq!(record.timestamp_ns, expect_seq, "FIFO order violated");
            assert_eq!(record, expected.pop_front().unwrap());
            expect_seq += 1;
        }
    }
    while let Some(record) = consumer.next() {
        assert_eq!(record, expected.pop_front().unwrap());
        expect_seq += 1;
    }
    assert!(expected.is_empty());
    assert_eq!(expect_seq, next_seq);
    assert!(ring.high_water_bytes() > 0);
    assert!(ring.consumer_heartbeat() > 0);
}

#[test]
fn cursor_wraparound_across_u32_boundary() {
    let cap: u32 = 1024;
    let mut buffer = TestBuffer::new(cap);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let mut ring = unsafe { SinkRing::init(base, len, cap, 0, OverflowMode::Block).unwrap() };
    // Park both free-running cursors just below u32::MAX at a position
    // that is ring-aligned (a multiple of cap keeps geometry honest).
    let start = u32::MAX - (u32::MAX % cap) - 4 * cap;
    ring.seed_cursors(start);
    let mut consumer = RefConsumer::new(base, cap);
    let mut expect = 0u64;
    for seq in 0..2_000u64 {
        let payload = patterned(seq, 100);
        loop {
            match ring.push(RecordType::Data, seq, 0, &payload) {
                PushOutcome::Written => break,
                PushOutcome::WouldBlock => {
                    let record = consumer.next().unwrap();
                    assert_eq!(record.timestamp_ns, expect);
                    assert_eq!(record.payload, patterned(expect, 100));
                    expect += 1;
                }
                PushOutcome::Dropped | PushOutcome::Oversized { .. } => unreachable!(),
            }
        }
    }
    while let Some(record) = consumer.next() {
        assert_eq!(record.timestamp_ns, expect);
        assert_eq!(record.payload, patterned(expect, 100));
        expect += 1;
    }
    assert_eq!(expect, 2_000);
    // Both cursors crossed the 2^32 boundary during the run.
    assert!(ring.tail() < start);
    assert_eq!(
        consumer.atomic_u32(OFF_HEAD).load(Ordering::Acquire),
        ring.tail()
    );
}

/// The consumer side is JavaScript with a writable view of the whole buffer,
/// so the published cursor can hold anything by the time of the next push.
/// The backing is larger than the declared ring: an escaped write lands in
/// the canary, inside memory this test owns.
#[test]
fn overwritten_tail_word_cannot_move_a_write_outside_the_ring() {
    const CAP: u32 = 1024;
    const CANARY: u8 = 0xA5;
    let ring_len = DATA_OFFSET + CAP as usize;
    for hostile in [CAP - 1, CAP - 4, CAP - 8, CAP - 24, 2 * CAP - 1, u32::MAX] {
        for terminal in [false, true] {
            let mut backing = vec![u64::from_ne_bytes([CANARY; 8]); ring_len / 8 + 64];
            let base = backing.as_mut_ptr().cast::<u8>();
            // SAFETY: the backing outlives the ring and covers more than `ring_len`.
            let mut ring =
                unsafe { SinkRing::init(base, ring_len, CAP, 0, OverflowMode::Block).unwrap() };
            ring.config_u32(OFF_TAIL).store(hostile, Ordering::Release);
            if terminal {
                ring.push_terminal(RecordType::Eof, 0, 0, &[7; 32], 0);
            } else {
                // Matching cursors read as an empty ring, so the push is admitted.
                ring.config_u32(OFF_HEAD).store(hostile, Ordering::Release);
                let _ = ring.push(RecordType::Data, 0, 0, &[7; 64]);
            }
            let outside = &backing[ring_len / 8..];
            assert!(
                outside.iter().all(|word| word.to_ne_bytes() == [CANARY; 8]),
                "tail word {hostile:#x} moved a write past the ring end"
            );
        }
    }
}

/// The bridge takes its base pointer through `ring_base`. Natively a pointer
/// with read-only provenance would pass too: this test is for Miri.
#[test]
fn ring_base_allows_writes_through_the_view() {
    const CAP: u32 = 1024;
    let mut words = vec![0u64; (DATA_OFFSET + CAP as usize) / 8];
    // SAFETY: the whole initialized u64 allocation viewed as bytes, exclusively.
    let view =
        unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 8) };
    let len = view.len();
    let base = ring_base(view);
    // SAFETY: `words` outlives the ring and has no other producer.
    let mut ring = unsafe { SinkRing::init(base, len, CAP, 0, OverflowMode::Block).unwrap() };
    let outcome = ring.push(RecordType::Data, 0, 0, &[7; 64]);
    assert_eq!(outcome, PushOutcome::Written);
    assert_eq!(
        words[(DATA_OFFSET + RECORD_HEADER_BYTES) / 8],
        u64::from_ne_bytes([7; 8])
    );
}

/// A consumer cursor ahead of the producer is impossible. It must read as a
/// full ring, not overflow the admission sum or corrupt the gauges.
#[test]
fn impossible_head_word_reads_as_a_full_ring() {
    const CAP: u32 = 1024;
    for (mode, refusal) in [
        (OverflowMode::Block, PushOutcome::WouldBlock),
        (OverflowMode::DropNewest, PushOutcome::Dropped),
    ] {
        for head in [1, 8, CAP, u32::MAX - CAP] {
            let mut buffer = TestBuffer::new(CAP);
            let base = buffer.base();
            let len = buffer.len();
            // SAFETY: `buffer` outlives the ring and has no other producer.
            let mut ring = unsafe { SinkRing::init(base, len, CAP, 0, mode).unwrap() };
            ring.config_u32(OFF_HEAD).store(head, Ordering::Release);
            let outcome = ring.push(RecordType::Data, 0, 0, &[7; 64]);
            assert_eq!(outcome, refusal, "head {head:#x}");
            assert_eq!(ring.high_water_bytes(), 0, "head {head:#x}");
            // The terminal still lands at the private tail, and the debug
            // reserve check does not panic on the JavaScript-written HEAD.
            let code = b"E_SINK_CLOSED";
            assert!(ring.push_terminal(RecordType::Error, 1, 0, code, 0));
            let consumer = RefConsumer::new(base, CAP);
            assert_eq!(consumer.read_u32(0, 0), 48, "head {head:#x}");
            assert_eq!(consumer.read_u32(0, 4) & 255, RecordType::Error as u32);
            assert_eq!(consumer.read_u32(0, 24), code.len() as u32);
            assert_eq!(
                ring.config_u32(OFF_TAIL).load(Ordering::Acquire),
                48,
                "head {head:#x}"
            );
        }
    }
}

#[test]
fn drop_newest_counts_and_discloses_gap() {
    let cap: u32 = 1024;
    let mut buffer = TestBuffer::new(cap);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let mut ring = unsafe {
        SinkRing::init(base, len, cap, FLAG_DROP_NEWEST, OverflowMode::DropNewest).unwrap()
    };
    let mut consumer = RefConsumer::new(base, cap);
    let payload = patterned(0, 200);
    let mut written = 0u64;
    let mut offset = 0u64;
    // Fill until drops start.
    loop {
        match ring.push(RecordType::Data, written, offset, &payload) {
            PushOutcome::Written => {
                // Three aligned 232-byte records fit before the 128-byte terminal reserve.
                assert!(written < 3, "data consumed terminal reserve");
                written += 1;
                offset += payload.len() as u64;
            }
            PushOutcome::Dropped => break,
            PushOutcome::WouldBlock => unreachable!("drop mode never blocks"),
            PushOutcome::Oversized { .. } => unreachable!("payloads stay within the cap"),
        }
    }
    assert_eq!(written, 3, "premature drop before reserve");
    let gap_start = offset;
    offset += payload.len() as u64; // first dropped record
    // Two more drops accumulate into the same pending gap.
    for _ in 0..2 {
        assert_eq!(
            ring.push(RecordType::Data, 99, offset, &payload),
            PushOutcome::Dropped
        );
        offset += payload.len() as u64;
    }
    assert_eq!(ring.dropped_records(), 3);
    assert_eq!(ring.dropped_bytes(), 3 * payload.len() as u64);
    // Drain two records; the next push must disclose the gap first.
    consumer.next().unwrap();
    consumer.next().unwrap();
    assert_eq!(
        ring.push(RecordType::Data, written, offset, &payload),
        PushOutcome::Written
    );
    let mut kinds = Vec::new();
    while let Some(record) = consumer.next() {
        if kinds.last() == Some(&(RecordType::DropGap as u8)) {
            assert_eq!(
                record.stream_offset,
                gap_start + 600,
                "three consecutive drops"
            );
            assert_eq!(record.payload, payload);
        }
        if record.kind == RecordType::DropGap as u8 {
            assert_eq!(record.aux, 3);
            assert_eq!(record.stream_offset, gap_start);
        }
        kinds.push(record.kind);
    }
    assert!(kinds.contains(&(RecordType::DropGap as u8)));
    // The gap precedes the record written after it.
    let gap_index = kinds
        .iter()
        .position(|k| *k == RecordType::DropGap as u8)
        .unwrap();
    assert_eq!(kinds[gap_index + 1], RecordType::Data as u8);
}

#[test]
fn terminal_always_commits_and_is_exactly_once() {
    let cap: u32 = 1024;
    // Sweep tail geometry: park the tail at every 8-byte alignment class
    // near the region end, fill to the usable limit, and require the
    // terminal to commit from the reserve every time.
    for park in 0..28u32 {
        let mut buffer = TestBuffer::new(cap);
        let base = buffer.base();
        let len = buffer.len();
        // SAFETY: `buffer` outlives the ring and has no other producer.
        let mut ring = unsafe { SinkRing::init(base, len, cap, 0, OverflowMode::Block).unwrap() };
        let mut consumer = RefConsumer::new(base, cap);
        // Position the tail: write one record whose padded length lands
        // the tail at an arbitrary spot, then drain it so fill is zero.
        let plen = (park * 8) as usize;
        ring.push(RecordType::Data, 0, 0, &patterned(0, plen));
        consumer.next().unwrap();
        // Fill with mid-size records until WouldBlock.
        let filler = patterned(1, 96);
        while ring.push(RecordType::Data, 1, 0, &filler) == PushOutcome::Written {}
        // Terminal with the largest allowed payload must still commit.
        let code = b"E_SINK_STALLED_MAX_LEN_PAD_PAD__";
        assert_eq!(code.len(), MAX_TERMINAL_PAYLOAD_BYTES);
        assert!(ring.push_terminal(RecordType::Error, 7, 0, code, 0));
        assert!(!ring.push_terminal(RecordType::Error, 8, 0, code, 0));
        assert_eq!(ring.state(), STATE_TERMINAL_COMMITTED);
        // The consumer sees every filler record, then the terminal, in
        // order and intact.
        let mut last = None;
        while let Some(record) = consumer.next() {
            last = Some(record);
        }
        let last = last.unwrap();
        assert_eq!(last.kind, RecordType::Error as u8);
        assert_eq!(last.payload, code);
    }
}

#[test]
fn exited_state_is_visible() {
    let mut buffer = TestBuffer::new(1024);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let ring = unsafe {
        SinkRing::init(base, len, 1024, FLAG_PRODUCER_NOTIFIES, OverflowMode::Block).unwrap()
    };
    ring.set_exited();
    assert_eq!(ring.state(), STATE_EXITED);
    let consumer = RefConsumer::new(base, 1024);
    assert_eq!(
        consumer.atomic_u32(OFF_FLAGS).load(Ordering::Relaxed),
        FLAG_PRODUCER_NOTIFIES
    );
}

#[test]
fn deframer_cuts_frames_at_every_split_point() {
    let config = FramingConfig {
        header_bytes: 8,
        length_offset: 2,
        length_width: 2,
        little_endian: true,
        length_includes_header: false,
        max_frame_bytes: 512,
    };
    // Three frames with varied payload sizes, concatenated.
    let mut wire = Vec::new();
    let mut frames = Vec::new();
    for (seq, plen) in [(1u8, 0usize), (2, 33), (3, 120)] {
        let mut frame = vec![seq, 0xAA, 0, 0, 0, 0, 0, 0];
        frame[2..4].copy_from_slice(&(plen as u16).to_le_bytes());
        frame.extend(patterned(seq as u64, plen));
        wire.extend_from_slice(&frame);
        frames.push(frame);
    }
    for split in 0..=wire.len() {
        let mut owned = Deframer::new(config.clone().validate().unwrap());
        let mut output = Vec::new();
        for part in [&wire[..split], &wire[split..]] {
            owned
                .push_bytes(&bytes::Bytes::copy_from_slice(part), &mut output)
                .unwrap();
        }
        assert_eq!(output, frames, "owned split at {split}");
        assert_eq!(owned.pending_bytes(), 0);
    }
}

#[test]
fn deframer_variants_and_faults() {
    // Big-endian, length includes header.
    let config = FramingConfig {
        header_bytes: 4,
        length_offset: 0,
        length_width: 4,
        little_endian: false,
        length_includes_header: true,
        max_frame_bytes: 64,
    };
    let mut deframer = Deframer::new(config.clone().validate().unwrap());
    let mut frame = 12u32.to_be_bytes().to_vec();
    frame.extend(patterned(9, 8));
    let mut out = Vec::new();
    deframer
        .push_bytes(&bytes::Bytes::from(frame), &mut out)
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].len(), 12);
    // Claimed length below header size is a wire fault.
    let mut deframer = Deframer::new(config.clone().validate().unwrap());
    assert_eq!(
        deframer.push_bytes(
            &bytes::Bytes::copy_from_slice(&2u32.to_be_bytes()),
            &mut out
        ),
        Err(FrameFault::ShorterThanHeader {
            claimed: 2,
            header: 4
        })
    );
    // Oversized frame is a wire fault.
    let mut deframer = Deframer::new(config.validate().unwrap());
    assert_eq!(
        deframer.push_bytes(
            &bytes::Bytes::copy_from_slice(&65u32.to_be_bytes()),
            &mut out
        ),
        Err(FrameFault::TooLarge { total: 65, max: 64 })
    );
    // Invalid configs are rejected up front.
    assert!(
        FramingConfig {
            header_bytes: 0,
            length_offset: 0,
            length_width: 1,
            little_endian: true,
            length_includes_header: false,
            max_frame_bytes: 16,
        }
        .validate()
        .is_err()
    );
    assert!(
        FramingConfig {
            header_bytes: 4,
            length_offset: 3,
            length_width: 2,
            little_endian: true,
            length_includes_header: false,
            max_frame_bytes: 16,
        }
        .validate()
        .is_err()
    );
}

fn wide_config(includes_header: bool, little_endian: bool) -> FramingConfig {
    FramingConfig {
        header_bytes: 8,
        length_offset: 0,
        length_width: 8,
        little_endian,
        length_includes_header: includes_header,
        max_frame_bytes: 1024,
    }
}

fn encode_len(value: u64, little_endian: bool) -> [u8; 8] {
    if little_endian {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    }
}

/// Run a header through the whole-chunk and the staged path, require the
/// same frame fault from both, and return it.
fn assert_frame_fault(config: &FramingConfig, header: [u8; 8]) -> FrameFault {
    let mut deframer = Deframer::new(config.clone().validate().unwrap());
    let mut out = Vec::new();
    let fault = deframer
        .push_bytes(&bytes::Bytes::copy_from_slice(&header), &mut out)
        .expect_err("push_bytes must fault");
    assert!(
        fault.to_string().starts_with("E_SINK_FRAME_FAULT: "),
        "{fault}"
    );
    assert!(out.is_empty());
    // Same header arriving split across the staging path.
    let mut deframer = Deframer::new(config.clone().validate().unwrap());
    deframer
        .push_bytes(&bytes::Bytes::copy_from_slice(&header[..3]), &mut out)
        .unwrap();
    let staged = deframer
        .push_bytes(&bytes::Bytes::copy_from_slice(&header[3..]), &mut out)
        .expect_err("staged push_bytes must fault");
    assert_eq!(staged, fault);
    assert!(out.is_empty());
    fault
}

#[test]
fn frame_len_rejects_wrapping_and_oversized_lengths() {
    for little_endian in [false, true] {
        let config = wide_config(false, little_endian);
        let header = config.header_bytes as u64;
        for value in [u64::MAX, u64::MAX - header + 1] {
            assert_eq!(
                assert_frame_fault(&config, encode_len(value, little_endian)),
                FrameFault::Overflow { claimed: value }
            );
        }
        for value in [
            u64::MAX - header,
            u64::MAX - header - 1,
            config.max_frame_bytes as u64 - header + 1,
        ] {
            let fault = assert_frame_fault(&config, encode_len(value, little_endian));
            assert!(
                matches!(fault, FrameFault::TooLarge { total, max: 1024 } if total == value + header),
                "{fault:?}"
            );
        }
        // Exactly at the cap is accepted.
        let framing = config.clone().validate().unwrap();
        let ok = config.max_frame_bytes as u64 - header;
        assert_eq!(
            framing.frame_len(&encode_len(ok, little_endian)),
            Ok(config.max_frame_bytes)
        );
        // Zero-length payload is legitimate and advances by the header.
        assert_eq!(framing.frame_len(&encode_len(0, little_endian)), Ok(8));
    }
}

#[test]
fn frame_len_rejects_wrapping_lengths_that_include_the_header() {
    for little_endian in [false, true] {
        let config = wide_config(true, little_endian);
        for value in [0u64, 7] {
            let fault = assert_frame_fault(&config, encode_len(value, little_endian));
            assert!(
                matches!(fault, FrameFault::ShorterThanHeader { claimed, header: 8 } if claimed == value),
                "shorter-than-header fault misreported: {fault:?}"
            );
            assert_eq!(
                fault.to_string(),
                format!(
                    "E_SINK_FRAME_FAULT: claimed length {value} is shorter than the 8 byte header"
                )
            );
        }
        for value in [u64::MAX, u64::MAX - 7, 1025] {
            assert_eq!(
                assert_frame_fault(&config, encode_len(value, little_endian)),
                FrameFault::TooLarge {
                    total: value,
                    max: 1024
                }
            );
        }
        let framing = config.validate().unwrap();
        assert_eq!(framing.frame_len(&encode_len(8, little_endian)), Ok(8));
        assert_eq!(
            framing.frame_len(&encode_len(1024, little_endian)),
            Ok(1024)
        );
    }
}

#[test]
fn zero_payload_frames_advance_without_looping() {
    let config = wide_config(false, false);
    let mut wire = Vec::new();
    for _ in 0..5 {
        wire.extend_from_slice(&0u64.to_be_bytes());
    }
    let mut deframer = Deframer::new(config.validate().unwrap());
    let mut out = Vec::new();
    deframer
        .push_bytes(&bytes::Bytes::from(wire), &mut out)
        .unwrap();
    assert_eq!(out.len(), 5);
    assert!(out.iter().all(|frame| frame.len() == 8));
    assert_eq!(deframer.pending_bytes(), 0);
}

struct TaskHarness {
    stopped: tokio::sync::oneshot::Receiver<u32>,
    tx: tokio::sync::mpsc::Sender<std::result::Result<bytes::Bytes, SinkWireError>>,
    counters: std::sync::Arc<SinkCounters>,
    stop: std::sync::Arc<SinkStop>,
    exited: std::sync::Arc<SinkStop>,
    task: tokio::task::JoinSet<TestBuffer>,
}

// JoinSet aborts on unwinding. The writer owns its allocation even if
// cancellation is delayed. Only a successful join returns it for inspection.
async fn finish_writer(mut task: tokio::task::JoinSet<TestBuffer>, ms: u64) -> TestBuffer {
    let wait = std::time::Duration::from_millis(ms);
    match tokio::time::timeout(wait, task.join_next()).await {
        Ok(done) => done.expect("writer missing").expect("sink writer failed"),
        Err(_) => {
            task.abort_all();
            tokio::time::timeout(std::time::Duration::from_secs(2), task.shutdown())
                .await
                .expect("writer cleanup timed out");
            panic!("sink writer exceeded {ms} ms");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn writer_failure_and_timeout_are_distinct_and_both_reap_the_task() {
    for (stall, diagnostic) in [
        (true, "sink writer exceeded 500 ms"),
        (false, "sink writer failed"),
    ] {
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(async move {
            let buffer = TestBuffer::new(1024);
            let _retained = tx;
            if stall {
                std::future::pending::<()>().await;
            } else {
                panic!("injected writer failure");
            }
            buffer
        });
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::spawn(finish_writer(tasks, 500)),
        )
        .await
        .expect("writer monitor hung");
        let Err(error) = result else {
            panic!("failed writer accepted");
        };
        let payload = error.into_panic();
        let text = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap();
        assert!(
            text.contains(diagnostic),
            "unexpected writer failure {text}"
        );
        assert_eq!(
            rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed),
            "writer retained its allocation"
        );
    }
}

fn spawn_task_harness(
    data_capacity: u32,
    flags: u32,
    mode: OverflowMode,
    config_framing: Option<FramingConfig>,
    backpressure_timeout: std::time::Duration,
    idle_timeout: Option<std::time::Duration>,
) -> TaskHarness {
    let mut buffer = TestBuffer::new(data_capacity);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let ring = unsafe { SinkRing::init(base, len, data_capacity, flags, mode).unwrap() };
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let counters = std::sync::Arc::new(SinkCounters::default());
    let stop = std::sync::Arc::new(SinkStop::new());
    let exited = std::sync::Arc::new(SinkStop::new());
    let config = SinkTaskConfig {
        clock: SinkClock::Monotonic,
        framing: config_framing.map(|f| Deframer::new(f.validate().unwrap())),
        backpressure_timeout,
        idle_timeout,
        base_offset: 0,
    };
    let (observed, stopped) = tokio::sync::oneshot::channel();
    let writer = run_sink_task(
        SinkSource::Test(rx, Some(observed)),
        ring,
        config,
        std::sync::Arc::clone(&counters),
        std::sync::Arc::clone(&stop),
        SinkExitGuard::new(std::sync::Arc::clone(&exited), || {}),
        (),
    );
    let mut task = tokio::task::JoinSet::new();
    task.spawn(async move {
        writer.await;
        buffer
    });
    TaskHarness {
        stopped,
        tx,
        counters,
        stop,
        exited,
        task,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_raw_mode_records_chunks_and_eof() {
    let cap: u32 = 4096;
    let harness = spawn_task_harness(
        cap,
        0,
        OverflowMode::Block,
        None,
        std::time::Duration::from_secs(5),
        None,
    );
    for seq in 0..3u64 {
        harness
            .tx
            .send_timeout(
                Ok(bytes::Bytes::from(patterned(seq, 50))),
                std::time::Duration::from_secs(2),
            )
            .await
            .unwrap();
    }
    drop(harness.tx); // channel close = EOF
    let mut buffer = finish_writer(harness.task, 3000).await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), harness.stopped)
            .await
            .unwrap()
            .is_err(),
        "EOF must not stop a finished peer"
    );
    assert!(harness.exited.fired());
    assert_eq!(harness.counters.records.load(Ordering::Relaxed), 3);
    assert_eq!(harness.counters.bytes_in.load(Ordering::Relaxed), 150);
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_EOF
    );
    let mut consumer = RefConsumer::new(buffer.base(), cap);
    for seq in 0..3u64 {
        let record = consumer.next().unwrap();
        assert_eq!(record.kind, RecordType::Data as u8);
        assert_eq!(record.stream_offset, seq * 50);
        assert_eq!(record.payload, patterned(seq, 50));
        assert!(record.timestamp_ns > 0);
    }
    let terminal = consumer.next().unwrap();
    assert_eq!(terminal.kind, RecordType::Eof as u8);
    assert_eq!(terminal.stream_offset, 150);
    assert!(consumer.next().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_framed_mode_emits_messages_and_faults() {
    let framing = FramingConfig {
        header_bytes: 4,
        length_offset: 0,
        length_width: 2,
        little_endian: true,
        length_includes_header: false,
        max_frame_bytes: 256,
    };
    let cap: u32 = 4096;
    let harness = spawn_task_harness(
        cap,
        FLAG_FRAMING,
        OverflowMode::Block,
        Some(framing),
        std::time::Duration::from_secs(5),
        None,
    );
    // Two frames, the second split across chunks.
    let mut frame_a = vec![10, 0, 0xAA, 0xBB];
    frame_a[0..2].copy_from_slice(&10u16.to_le_bytes());
    frame_a.extend(patterned(1, 10));
    let mut frame_b = vec![0, 0, 0xCC, 0xDD];
    frame_b[0..2].copy_from_slice(&30u16.to_le_bytes());
    frame_b.extend(patterned(2, 30));
    let mut wire = frame_a.clone();
    wire.extend_from_slice(&frame_b);
    let (first, second) = wire.split_at(frame_a.len() + 7);
    harness
        .tx
        .send_timeout(
            Ok(bytes::Bytes::copy_from_slice(first)),
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
    harness
        .tx
        .send_timeout(
            Ok(bytes::Bytes::copy_from_slice(second)),
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
    // A frame claiming more than max_frame_bytes is a wire fault.
    let mut oversized = vec![0, 0, 0, 0];
    oversized[0..2].copy_from_slice(&1000u16.to_le_bytes());
    harness
        .tx
        .send_timeout(
            Ok(bytes::Bytes::from(oversized)),
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
    let mut buffer = finish_writer(harness.task, 3000).await;
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_ERROR
    );
    let mut consumer = RefConsumer::new(buffer.base(), cap);
    let a = consumer.next().unwrap();
    assert_eq!(a.kind, RecordType::Message as u8);
    assert_eq!(a.payload, frame_a);
    assert_eq!(a.stream_offset, 0);
    let b = consumer.next().unwrap();
    assert_eq!(b.payload, frame_b);
    assert_eq!(b.stream_offset, frame_a.len() as u64);
    let terminal = consumer.next().unwrap();
    assert_eq!(terminal.kind, RecordType::Error as u8);
    assert_eq!(terminal.payload, b"E_SINK_FRAME_FAULT");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_delivers_every_complete_frame_before_a_fault_at_any_split() {
    let framing = FramingConfig {
        header_bytes: 4,
        length_offset: 0,
        length_width: 2,
        little_endian: true,
        length_includes_header: false,
        max_frame_bytes: 256,
    };
    let frame = |len: u16, seq: u64| {
        let mut frame = len.to_le_bytes().to_vec();
        frame.extend([0xAA, 0xBB]);
        frame.extend(patterned(seq, len as usize));
        frame
    };
    let (good_a, good_b) = (frame(10, 1), frame(5, 2));
    let mut wire = good_a.clone();
    wire.extend_from_slice(&good_b);
    // A header claiming more than max_frame_bytes.
    wire.extend_from_slice(&[0xE8, 0x03, 0, 0]);
    let cap: u32 = 4096;
    for split in 0..=wire.len() {
        let harness = spawn_task_harness(
            cap,
            FLAG_FRAMING,
            OverflowMode::Block,
            Some(framing.clone()),
            std::time::Duration::from_secs(5),
            None,
        );
        // An empty part carries nothing. After a whole wire, the task may
        // already have ended on the fault and closed its channel.
        for part in [&wire[..split], &wire[split..]] {
            if part.is_empty() {
                continue;
            }
            harness
                .tx
                .send_timeout(
                    Ok(bytes::Bytes::copy_from_slice(part)),
                    std::time::Duration::from_secs(2),
                )
                .await
                .unwrap();
        }
        let mut buffer = finish_writer(harness.task, 3000).await;
        let mut consumer = RefConsumer::new(buffer.base(), cap);
        let mut messages = Vec::new();
        let terminal = loop {
            let record = consumer.next().expect("the task must end with a terminal");
            if record.kind != RecordType::Message as u8 {
                break record;
            }
            messages.push((record.stream_offset, record.payload));
        };
        assert_eq!(
            messages,
            vec![(0, good_a.clone()), (good_a.len() as u64, good_b.clone())],
            "good frames before a fault must be delivered (split {split})"
        );
        assert_eq!(terminal.kind, RecordType::Error as u8, "split {split}");
        assert_eq!(terminal.payload, b"E_SINK_FRAME_FAULT", "split {split}");
        assert_eq!(
            terminal.stream_offset,
            (good_a.len() + good_b.len()) as u64,
            "split {split}"
        );
        assert!(consumer.next().is_none(), "split {split}");
        assert_eq!(harness.counters.records.load(Ordering::Relaxed), 2);
        assert_eq!(
            harness.counters.task_state.load(Ordering::Acquire),
            TASK_ERROR
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_oversized_record_ends_with_an_internal_terminal() {
    let cap: u32 = 1024;
    let harness = spawn_task_harness(
        cap,
        0,
        OverflowMode::Block,
        None,
        std::time::Duration::from_secs(5),
        None,
    );
    let cap_bytes = max_payload_bytes(cap);
    for len in [50, cap_bytes + 1] {
        harness
            .tx
            .send_timeout(
                Ok(bytes::Bytes::from(patterned(len as u64, len))),
                std::time::Duration::from_secs(2),
            )
            .await
            .unwrap();
    }
    drop(harness.tx);
    let mut buffer = finish_writer(harness.task, 3000).await;
    let mut consumer = RefConsumer::new(buffer.base(), cap);
    let first = consumer.next().unwrap();
    assert_eq!(first.kind, RecordType::Data as u8);
    assert_eq!(first.payload, patterned(50, 50));
    let terminal = consumer.next().unwrap();
    assert_eq!(
        (terminal.kind, terminal.payload.as_slice()),
        (RecordType::Error as u8, &b"E_SINK_INTERNAL"[..]),
        "an oversized record must end the task with E_SINK_INTERNAL"
    );
    assert_eq!(terminal.stream_offset, (50 + cap_bytes + 1) as u64);
    assert!(consumer.next().is_none());
    assert_eq!(harness.counters.records.load(Ordering::Relaxed), 1);
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_ERROR
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_block_mode_stalls_without_consumer_heartbeat() {
    let cap: u32 = MIN_DATA_CAPACITY;
    let harness = spawn_task_harness(
        cap,
        0,
        OverflowMode::Block,
        None,
        std::time::Duration::from_millis(80),
        None,
    );
    let started = std::time::Instant::now();
    // More bytes than the ring holds, and nobody drains.
    for seq in 0..16u64 {
        match harness
            .tx
            .send_timeout(
                Ok(bytes::Bytes::from(patterned(seq, 200))),
                std::time::Duration::from_secs(2),
            )
            .await
        {
            Ok(()) => (),
            Err(tokio::sync::mpsc::error::SendTimeoutError::Closed(_)) => break,
            Err(tokio::sync::mpsc::error::SendTimeoutError::Timeout(_)) => {
                panic!("sink input stalled")
            }
        }
    }
    let mut buffer = finish_writer(harness.task, 3000).await;
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(80),
        "fullness alone must not trigger an early stall"
    );
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), harness.stopped)
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_STALLED
    );
    // The terminal committed from the reserve even though the ring was
    // full; it is the last record.
    let mut consumer = RefConsumer::new(buffer.base(), cap);
    let mut last = None;
    while let Some(record) = consumer.next() {
        last = Some(record);
    }
    let last = last.unwrap();
    assert_eq!(last.kind, RecordType::Error as u8);
    assert_eq!(last.payload, b"E_SINK_STALLED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_stop_commits_closed_terminal() {
    let cap: u32 = 4096;
    let harness = spawn_task_harness(
        cap,
        0,
        OverflowMode::Block,
        None,
        std::time::Duration::from_secs(5),
        None,
    );
    harness
        .tx
        .send_timeout(
            Ok(bytes::Bytes::from(patterned(0, 20))),
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
    harness.stop.fire();
    let mut buffer = finish_writer(harness.task, 3000).await;
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), harness.stopped)
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_CLOSED
    );
    let mut consumer = RefConsumer::new(buffer.base(), cap);
    let mut last = None;
    while let Some(record) = consumer.next() {
        last = Some(record);
    }
    assert_eq!(last.unwrap().payload, b"E_SINK_CLOSED");
}

#[test]
fn exit_guard_fires_exited_then_callback_once_on_normal_drop() {
    let exited = std::sync::Arc::new(SinkStop::new());
    let calls = std::sync::Arc::new(AtomicU32::new(0));
    let seen_exited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (callback_calls, seen, callback_exited) = (
            std::sync::Arc::clone(&calls),
            std::sync::Arc::clone(&seen_exited),
            std::sync::Arc::clone(&exited),
        );
        let _guard = SinkExitGuard::new(std::sync::Arc::clone(&exited), move || {
            seen.store(callback_exited.fired(), Ordering::SeqCst);
            callback_calls.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!exited.fired());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    assert!(exited.fired());
    assert!(seen_exited.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn exit_guard_fires_on_panic_unwind() {
    let exited = std::sync::Arc::new(SinkStop::new());
    let calls = std::sync::Arc::new(AtomicU32::new(0));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let calls = std::sync::Arc::clone(&calls);
        let _guard = SinkExitGuard::new(std::sync::Arc::clone(&exited), move || {
            calls.fetch_add(1, Ordering::SeqCst);
        });
        panic!("task body panicked");
    }));
    assert!(result.is_err());
    assert!(exited.fired());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// The task future dropped before it ever ran (abort / runtime teardown)
/// still reports exit and runs the callback once.
#[tokio::test]
async fn task_exit_callback_runs_once_when_the_future_is_cancelled() {
    let cap: u32 = 4096;
    let mut buffer = TestBuffer::new(cap);
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let ring = unsafe {
        SinkRing::init(buffer.base(), buffer.len(), cap, 0, OverflowMode::Block).unwrap()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let calls = std::sync::Arc::new(AtomicU32::new(0));
    let exited = std::sync::Arc::new(SinkStop::new());
    let task = tokio::spawn(run_sink_task(
        SinkSource::Test(rx, None),
        ring,
        SinkTaskConfig {
            clock: SinkClock::Monotonic,
            framing: None,
            backpressure_timeout: std::time::Duration::from_secs(5),
            idle_timeout: None,
            base_offset: 0,
        },
        std::sync::Arc::new(SinkCounters::default()),
        std::sync::Arc::new(SinkStop::new()),
        SinkExitGuard::new(std::sync::Arc::clone(&exited), {
            let calls = std::sync::Arc::clone(&calls);
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
            }
        }),
        buffer,
    ));
    // Current-thread runtime and no yield between spawn and abort.
    task.abort();
    let err = tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap_err();
    assert!(err.is_cancelled());
    assert!(exited.fired());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    drop(tx);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_exit_callback_runs_once_after_eof() {
    let cap: u32 = 4096;
    let mut buffer = TestBuffer::new(cap);
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let ring = unsafe {
        SinkRing::init(buffer.base(), buffer.len(), cap, 0, OverflowMode::Block).unwrap()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let calls = std::sync::Arc::new(AtomicU32::new(0));
    let exited = std::sync::Arc::new(SinkStop::new());
    let task = tokio::spawn(run_sink_task(
        SinkSource::Test(rx, None),
        ring,
        SinkTaskConfig {
            clock: SinkClock::Monotonic,
            framing: None,
            backpressure_timeout: std::time::Duration::from_secs(5),
            idle_timeout: None,
            base_offset: 0,
        },
        std::sync::Arc::new(SinkCounters::default()),
        std::sync::Arc::new(SinkStop::new()),
        SinkExitGuard::new(std::sync::Arc::clone(&exited), {
            let calls = std::sync::Arc::clone(&calls);
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
            }
        }),
        buffer,
    ));
    drop(tx);
    tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert!(exited.fired());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// A stop that lands before the task ever parks must still end it: the
/// source stays idle, so only the stop can wake the task.
#[tokio::test]
async fn task_stop_fired_before_first_poll_exits_on_idle_source() {
    stop_idle_source().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_stop_races_idle_source_startup() {
    for _ in 0..50 {
        stop_idle_source().await;
    }
}

async fn stop_idle_source() {
    let cap: u32 = 4096;
    let harness = spawn_task_harness(
        cap,
        0,
        OverflowMode::Block,
        None,
        std::time::Duration::from_secs(5),
        None,
    );
    harness.stop.fire();
    finish_writer(harness.task, 500).await;
    assert!(harness.exited.fired());
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_CLOSED
    );
    drop(harness.tx);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_wire_reset_carries_app_code() {
    let cap: u32 = 4096;
    let harness = spawn_task_harness(
        cap,
        0,
        OverflowMode::Block,
        None,
        std::time::Duration::from_secs(5),
        None,
    );
    harness
        .tx
        .send_timeout(
            Err(SinkWireError {
                kind: RecordType::Reset,
                code: "E_STREAM_RESET",
                aux: 42,
            }),
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
    let mut buffer = finish_writer(harness.task, 3000).await;
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_RESET
    );
    let mut consumer = RefConsumer::new(buffer.base(), cap);
    let terminal = consumer.next().unwrap();
    assert_eq!(terminal.kind, RecordType::Reset as u8);
    assert_eq!(terminal.aux, 42);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_drop_newest_survives_full_ring_and_idle_deadline_ends_it() {
    let cap: u32 = MIN_DATA_CAPACITY;
    let harness = spawn_task_harness(
        cap,
        FLAG_DROP_NEWEST,
        OverflowMode::DropNewest,
        None,
        std::time::Duration::from_secs(5),
        Some(std::time::Duration::from_millis(60)),
    );
    let before = SINK_DROPPED_RECORDS_TOTAL.load(Ordering::Relaxed);
    // Keep sending well past capacity: never blocks, drops instead, and
    // the idle deadline (heartbeat frozen) eventually ends the task.
    let start = std::time::Instant::now();
    loop {
        match harness
            .tx
            .send_timeout(
                Ok(bytes::Bytes::from(patterned(0, 200))),
                std::time::Duration::from_secs(2),
            )
            .await
        {
            Ok(()) => (),
            Err(tokio::sync::mpsc::error::SendTimeoutError::Closed(_)) => break,
            Err(tokio::sync::mpsc::error::SendTimeoutError::Timeout(_)) => {
                panic!("sink input stalled")
            }
        }
        if start.elapsed() > std::time::Duration::from_secs(3) {
            panic!("idle deadline never fired");
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let buffer = finish_writer(harness.task, 3000).await;
    let dropped = &buffer.0[OFF_DROPPED_RECORDS / 8];
    assert!(*dropped > 0, "this sink must report drops");
    assert_eq!(
        harness.counters.task_state.load(Ordering::Acquire),
        TASK_STALLED
    );
    assert!(SINK_DROPPED_RECORDS_TOTAL.load(Ordering::Relaxed) > before);
}

/// Byte-exact pin of LAYOUT_VERSION 1: a fixed scenario must serialize
/// to exactly these bytes. The TS RingWriter/SinkReader (phases 4-5)
/// replay this same scenario against this dump. If this test breaks, the
/// layout changed: bump LAYOUT_VERSION or fix the regression.
#[test]
fn golden_vector_layout_v1() {
    let cap: u32 = 1024;
    let mut buffer = TestBuffer::new(cap);
    let base = buffer.base();
    let len = buffer.len();
    // SAFETY: `buffer` outlives the ring and has no other producer.
    let mut ring = unsafe {
        SinkRing::init(
            base,
            len,
            cap,
            FLAG_FRAMING | FLAG_CLOCK_WALL,
            OverflowMode::Block,
        )
        .unwrap()
    };
    ring.push(RecordType::Data, 0x0102_0304_0506_0708, 0, &patterned(7, 5));
    ring.push(
        RecordType::Message,
        0x1112_1314_1516_1718,
        5,
        &patterned(8, 40),
    );
    ring.push_terminal(RecordType::Reset, 0x2122_2324_2526_2728, 45, &[], 77);

    let dump: Vec<u8> = (0..DATA_OFFSET + 160)
        .map(|i| {
            // SAFETY: `i` stays below DATA_OFFSET + 160, inside `buffer`.
            let byte = unsafe { base.add(i) };
            // SAFETY: as above; the ring is idle while the dump is read.
            unsafe { byte.read() }
        })
        .collect();
    let hex: String = dump.iter().map(|b| format!("{b:02x}")).collect();
    // Spot-check the load-bearing fields before pinning the whole dump:
    // records at 0 / 40 / 112 (recLen 40, 72, 32), TAIL = 144.
    let consumer = RefConsumer::new(base, cap);
    assert_eq!(consumer.atomic_u32(OFF_TAIL).load(Ordering::Relaxed), 144);
    assert_eq!(consumer.read_u32(0, 0), 40);
    assert_eq!(consumer.read_u32(40, 0), 72);
    assert_eq!(consumer.read_u32(112, 0), 32);
    assert_eq!(consumer.read_u32(112, 28), 77);
    let expected = "4b535457010000000004000005000000c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000900000000100000000000000000000000000000000000000900000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000028000000010000000807060504030201000000000000000005000000000000000708090a0b000000480000000200000018171615141312110500000000000000280000000000000008090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f200000000500000028272625242322212d00000000000000000000004d00000000000000000000000000000000000000";
    assert_eq!(hex, expected, "layout v1 golden vector drifted");
}

#[test]
fn sink_slots_refuse_overflow_and_return_every_permit() {
    // A separate test process owns the process-wide counter exclusively.
    const CHILD: &str = "WT_TEST_SLOT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env(CHILD, "1");
        crate::lib_tests::run_exact_child(
            command,
            std::thread::current().name().unwrap(),
            std::time::Duration::from_secs(15),
        )
        .unwrap_or_else(|e| panic!("sink slots: {e}"));
        return;
    }
    let mut held: Vec<_> = (0..1024)
        .map(|_| try_acquire_sink_slot().expect("within cap"))
        .collect();
    assert!(try_acquire_sink_slot().is_none());
    drop(held.pop());
    held.push(try_acquire_sink_slot().expect("returned permit"));
    assert!(try_acquire_sink_slot().is_none());
    drop(held);
    assert_eq!(SINKS_ACTIVE.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[test]
fn exact_tail_cost_distinguishes_normal_padding_and_wrap() {
    // At byte 928 there are 96 bytes left. Probe both inclusive boundaries
    // and one aligned size on each side of the wrap threshold.
    for (length, cost, stored) in [(32, 64, 64), (40, 96, 96), (64, 96, 96), (72, 200, 104)] {
        let mut buffer = TestBuffer::new(1024);
        let base = buffer.base();
        // SAFETY: the aligned backing buffer outlives the ring and synchronous reader.
        let mut ring =
            unsafe { SinkRing::init(base, buffer.len(), 1024, 0, OverflowMode::Block).unwrap() };
        let mut consumer = RefConsumer::new(base, 1024);
        assert_eq!(
            ring.push(RecordType::Data, 0, 0, &[7; 225]),
            PushOutcome::Oversized { len: 225, cap: 224 }
        );
        assert_eq!(ring.fill(), 0);
        for size in [224, 224, 224, 128] {
            let payload = vec![3; size];
            assert_eq!(
                ring.push(RecordType::Data, 1, 0, &payload),
                PushOutcome::Written
            );
            assert_eq!(consumer.next().unwrap().payload, payload);
        }
        let data = vec![6; length];
        assert_eq!(
            ring.push(RecordType::Data, 2, 0, &data),
            PushOutcome::Written
        );
        assert_eq!(ring.fill(), cost);
        if cost == 200 {
            assert_eq!(consumer.read_u32(928, 0), 96);
            assert_eq!(consumer.read_u32(928, 4) & 255, RecordType::Wrap as u32);
        }
        assert_eq!(
            consumer.read_u32(if cost == 200 { 0 } else { 928 }, 0),
            stored
        );
        assert_eq!(consumer.next().unwrap().payload, data);
        assert_eq!(ring.fill(), 0);
        assert_eq!(ring.high_water_bytes(), 256);
    }
}

#[test]
fn terminal_reserves_space_before_disclosing_pending_gap() {
    for shift in [false, true] {
        let mut buffer = TestBuffer::new(1024);
        let base = buffer.base();
        // SAFETY: the backing buffer is aligned and retained until the reader is done.
        let mut ring = unsafe {
            SinkRing::init(
                base,
                buffer.len(),
                1024,
                FLAG_DROP_NEWEST,
                OverflowMode::DropNewest,
            )
            .unwrap()
        };
        let mut consumer = RefConsumer::new(base, 1024);
        if shift {
            assert_eq!(
                ring.push(RecordType::Data, 0, 0, &[4; 24]),
                PushOutcome::Written
            );
            consumer.next().unwrap();
        }
        for size in [224, 224, 224, 96] {
            assert_eq!(
                ring.push(RecordType::Data, 0, 0, &vec![5; size]),
                PushOutcome::Written
            );
        }
        assert_eq!(ring.fill(), 896);
        for offset in [768, 776] {
            assert_eq!(
                ring.push(RecordType::Data, 0, offset, &[6; 8]),
                PushOutcome::Dropped
            );
        }
        assert_eq!(ring.dropped_records(), 2);
        assert_eq!(ring.dropped_bytes(), 16);
        // Unshifted: gap + terminal cost 96. Shifted: 32 + WRAP 40 + 64
        // would cost 136, beyond the 128-byte reserve.
        assert!(ring.push_terminal(RecordType::Error, 1, 784, &[8; 32], 0));
        assert!(!ring.push_terminal(RecordType::Eof, 2, 784, &[], 0));
        for _ in 0..4 {
            assert_eq!(consumer.next().unwrap().kind, RecordType::Data as u8);
        }
        if !shift {
            let gap = consumer.next().unwrap();
            assert_eq!(gap.kind, RecordType::DropGap as u8);
            assert_eq!(gap.stream_offset, 768);
            assert_eq!(gap.aux, 2);
        }
        let terminal = consumer.next().unwrap();
        assert_eq!(terminal.kind, RecordType::Error as u8);
        assert_eq!(terminal.payload, [8; 32]);
        assert!(consumer.next().is_none());
    }
}

#[test]
fn pending_gap_and_next_data_are_admitted_together() {
    let mut buffer = TestBuffer::new(1024);
    let base = buffer.base();
    // SAFETY: the aligned region outlives both ring and synchronous reader.
    let mut ring = unsafe {
        SinkRing::init(
            base,
            buffer.len(),
            1024,
            FLAG_DROP_NEWEST,
            OverflowMode::DropNewest,
        )
        .unwrap()
    };
    let mut consumer = RefConsumer::new(base, 1024);
    let mut offset = 0;
    for size in [32, 224, 224, 224, 32] {
        assert_eq!(
            ring.push(RecordType::Data, 0, offset, &vec![7; size]),
            PushOutcome::Written
        );
        offset += size as u64;
    }
    assert_eq!(
        ring.push(RecordType::Data, 1, offset, &[8; 8]),
        PushOutcome::Dropped
    );
    consumer.next().unwrap();
    // Exactly 64 bytes of ordinary space. A 40-byte record fits alone but
    // the mandatory 32-byte gap makes it too large.
    assert_eq!(
        ring.push(RecordType::Data, 2, offset + 8, &[9; 8]),
        PushOutcome::Dropped
    );
    assert_eq!(ring.fill(), 832);
    consumer.next().unwrap();
    assert_eq!(
        ring.push(RecordType::Data, 3, offset + 16, &[10; 8]),
        PushOutcome::Written
    );
    for _ in 0..3 {
        consumer.next().unwrap();
    }
    let gap = consumer.next().unwrap();
    assert_eq!(gap.kind, RecordType::DropGap as u8);
    assert_eq!(gap.aux, 2);
    assert_eq!(gap.stream_offset, offset);
    assert_eq!(consumer.next().unwrap().payload, [10; 8]);
}

#[test]
fn layout_validation_rejects_bad_geometry_before_touching_memory() {
    let mut buffer = TestBuffer::new(1024);
    buffer.0.fill(0xa5a5_a5a5_a5a5_a5a5);
    let before = buffer.0.clone();
    let base = buffer.base();
    let len = buffer.len();
    // Only the validator sees these inputs. Never call unsafe init with them.
    for ptr in [std::ptr::null_mut(), base.wrapping_add(1)] {
        assert!(
            SinkRing::validate_layout(ptr.addr(), len, 1024).is_err(),
            "null and unaligned addresses must fail validation"
        );
        assert_eq!(buffer.0, before, "invalid geometry changed backing bytes");
    }
    for capacity in [512, 1536, 1 << 31] {
        assert!(
            SinkRing::validate_layout(base.addr(), usize::MAX, capacity).is_err(),
            "the ring requires a bounded power-of-two capacity"
        );
        assert_eq!(buffer.0, before, "invalid geometry changed backing bytes");
    }
    assert!(
        SinkRing::validate_layout(base.addr(), len - 1, 1024).is_err(),
        "one missing byte must reject the declared layout"
    );
    assert_eq!(buffer.0, before, "short layout changed backing bytes");
    assert!(SinkRing::validate_layout(base.addr(), len, 1024).is_ok());
}

#[test]
fn admission_and_placement_agree_with_the_last_header_boundary() {
    let mut buffer = TestBuffer::new(1024);
    // SAFETY: this aligned buffer outlives the ring. No records are written.
    let ring = unsafe {
        SinkRing::init(buffer.base(), buffer.len(), 1024, 0, OverflowMode::Block).unwrap()
    };
    // 96 bytes left. Leaving exactly one header is legal. Leaving only
    // 24 bytes requires padding. An overrun instead needs a new header.
    for (record, cost, stored) in [
        (64, 64, Some(64)),
        (72, 96, Some(96)),
        (96, 96, Some(96)),
        (104, 200, None),
    ] {
        assert_eq!(
            ring.cost_at(928, record),
            cost,
            "wrong admission cost for record {record}"
        );
        assert_eq!(
            SinkRing::stored_length(96, record),
            stored,
            "wrong placement for record {record}"
        );
    }
}

#[test]
fn maximum_record_publishes_payload_and_peak_occupancy() {
    let mut buffer = TestBuffer::new(1024);
    let base = buffer.base();
    // SAFETY: the aligned region outlives the only producer and synchronous reader.
    let mut ring =
        unsafe { SinkRing::init(base, buffer.len(), 1024, 0, OverflowMode::Block).unwrap() };
    let consumer = RefConsumer::new(base, 1024);
    let outcome = ring.push(RecordType::Data, 0, 0, &[0xab; 224]);
    assert_eq!(
        outcome,
        PushOutcome::Written,
        "an empty ring must admit a maximum-sized record"
    );
    assert_eq!(ring.fill(), 256, "data alone must not emit a phantom gap");
    assert_eq!(
        consumer.read_u32(0, 32),
        0xabab_abab,
        "the first payload word must be copied"
    );
    assert_eq!(ring.high_water_bytes(), 256, "the peak includes the header");
}

#[test]
fn full_ring_preserves_the_first_loss_and_queues_the_gap_before_eof() {
    let mut buffer = TestBuffer::new(1024);
    let base = buffer.base();
    // SAFETY: the backing region is aligned and retained until the reader is done.
    let mut ring = unsafe {
        SinkRing::init(
            base,
            buffer.len(),
            1024,
            FLAG_DROP_NEWEST,
            OverflowMode::DropNewest,
        )
        .unwrap()
    };
    let consumer = RefConsumer::new(base, 1024);
    let mut offset = 0;
    for size in [224, 224, 224, 96] {
        assert_eq!(
            ring.push(RecordType::Data, 0, offset, &vec![7; size]),
            PushOutcome::Written,
            "without losses all 896 ordinary bytes must be usable"
        );
        offset += size as u64;
    }
    for start in [768, 776] {
        assert_eq!(
            ring.push(RecordType::Data, 1, start, &[8; 8]),
            PushOutcome::Dropped
        );
    }
    assert_eq!(
        ring.pending_gap_start_offset, 768,
        "retain the first lost offset"
    );
    assert!(
        ring.push_terminal(RecordType::Eof, 2, 784, &[], 0),
        "the first terminal must win"
    );
    assert_eq!(ring.fill(), 960, "space remains for both gap and EOF");
    assert_eq!(consumer.read_u32(896, 4) & 255, RecordType::DropGap as u32);
    assert_eq!(consumer.read_u32(896, 28), 2);
    assert_eq!(consumer.read_u32(928, 4) & 255, RecordType::Eof as u32);
}

// Bytes alone cannot reveal reads or transient writes. Restrict the address
// to the alignment predicate and require validation before any init work.
#[test]
fn layout_validation_is_numeric_and_precedes_all_memory_access() {
    use syn::{Expr, ImplItem, Item, Stmt, parse_quote};
    fn body(source: &str, name: &str) -> syn::Block {
        let file = syn::parse_file(source).unwrap();
        let mut methods = file
            .items
            .into_iter()
            .filter_map(|item| match item {
                Item::Impl(i) if *i.self_ty == parse_quote!(SinkRing) => Some(i.items),
                _ => None,
            })
            .flatten()
            .filter_map(|item| match item {
                ImplItem::Fn(f) if f.sig.ident == name => Some(f.block),
                _ => None,
            });
        let result = methods.next().expect("missing ring method");
        assert!(methods.next().is_none(), "ambiguous ring method");
        result
    }
    let init = body(include_str!("stream_sink/ring.rs"), "init");
    assert_eq!(
        init.stmts.first(),
        Some(&parse_quote!(Self::validate_layout(base.addr(), len, data_capacity)?;)),
        "init must validate before accessing memory"
    );
    let source = include_str!("stream_sink/geometry.rs");
    let file = syn::parse_file(source).unwrap();
    assert!(file.attrs.contains(&parse_quote!(#![forbid(unsafe_code)])));
    let layout = body(source, "validate_layout");
    let predicates: [Expr; 3] = [
        parse_quote!(address == 0 || !address.is_multiple_of(8)),
        parse_quote!(
            !data_capacity.is_power_of_two()
                || !(MIN_DATA_CAPACITY..=MAX_DATA_CAPACITY).contains(&data_capacity)
        ),
        parse_quote!(len < DATA_OFFSET + data_capacity as usize),
    ];
    assert_eq!(
        layout.stmts.len(),
        4,
        "geometry must contain only numeric checks and success"
    );
    for (stmt, predicate) in layout.stmts[..3].iter().zip(predicates) {
        let Stmt::Expr(Expr::If(check), None) = stmt else {
            panic!("expected geometry check")
        };
        assert_eq!(*check.cond, predicate, "unexpected geometry operation");
        assert!(check.else_branch.is_none());
        // Diagnostics may interpolate the numeric inputs. No other work,
        // arbitrary macro arguments or calls may be hidden in these failure paths.
        let [Stmt::Expr(Expr::Return(ret), Some(_))] = &check.then_branch.stmts[..] else {
            panic!("geometry failure must return immediately")
        };
        let Some(Expr::Call(err)) = ret.expr.as_deref() else {
            panic!("expected Err")
        };
        assert_eq!(*err.func, parse_quote!(Err));
        assert_eq!(err.args.len(), 1);
        match &err.args[0] {
            Expr::Macro(m) if m.mac.path.is_ident("format") => {
                let args = m
                    .mac
                    .parse_body_with(
                        syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated,
                    )
                    .unwrap();
                assert!(
                    matches!(args.first(), Some(Expr::Lit(l)) if matches!(l.lit, syn::Lit::Str(_)))
                );
                assert!(
                    args.len() == 1
                        || (args.len() == 2
                            && args[1] == parse_quote!(DATA_OFFSET + data_capacity as usize))
                );
            }
            Expr::MethodCall(m)
                if m.method == "to_string"
                    && m.args.is_empty()
                    && matches!(&*m.receiver, Expr::Lit(l) if matches!(l.lit, syn::Lit::Str(_))) => {
            }
            _ => panic!("unexpected geometry diagnostic"),
        }
    }
    assert_eq!(
        layout.stmts.last(),
        Some(&Stmt::Expr(parse_quote!(Ok(())), None))
    );
}

#[tokio::test]
async fn task_drop_newest_survives_full_ring_and_idle_deadline_ends_it_safety() {
    use std::{sync::Arc, task::Context, time::Duration};
    let cap = MIN_DATA_CAPACITY;
    let mut buffer = TestBuffer::new(cap);
    // SAFETY: the writer is the sole producer and is dropped before buffer inspection.
    let mut ring = unsafe {
        SinkRing::init(
            buffer.base(),
            buffer.len(),
            cap,
            FLAG_DROP_NEWEST,
            OverflowMode::DropNewest,
        )
        .unwrap()
    };
    // Three quarter-ring records leave less than one record after terminal reserve.
    let payload = bytes::Bytes::from(vec![7; max_payload_bytes(cap)]);
    let mut offset = 0;
    for _ in 0..3 {
        assert!(matches!(
            ring.push(RecordType::Data, 0, offset, &payload),
            PushOutcome::Written
        ));
        offset += payload.len() as u64;
    }
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    let (observed, mut stopped) = tokio::sync::oneshot::channel();
    let counters = Arc::new(SinkCounters::default());
    let exited = Arc::new(SinkStop::new());
    let before = SINK_DROPPED_RECORDS_TOTAL.load(Ordering::Relaxed);
    {
        let mut writer = std::pin::pin!(run_sink_task(
            SinkSource::Test(rx, Some(observed)),
            ring,
            SinkTaskConfig {
                clock: SinkClock::Monotonic,
                framing: None,
                backpressure_timeout: Duration::from_secs(5),
                idle_timeout: Some(Duration::ZERO),
                base_offset: offset,
            },
            Arc::clone(&counters),
            Arc::new(SinkStop::new()),
            SinkExitGuard::new(Arc::clone(&exited), || {}),
            (),
        ));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        // The first drop establishes the heartbeat. The next unchanged sample expires it.
        tx.try_send(Ok(payload.clone())).unwrap();
        assert!(writer.as_mut().poll(&mut cx).is_pending());
        assert!(SINK_DROPPED_RECORDS_TOTAL.load(Ordering::Relaxed) > before);
        assert!(!exited.fired());
        tx.try_send(Ok(payload)).unwrap();
        assert!(writer.as_mut().poll(&mut cx).is_ready());
    }
    assert_eq!(buffer.0[OFF_DROPPED_RECORDS / 8], 2);
    assert_eq!(counters.task_state.load(Ordering::Acquire), TASK_STALLED);
    assert_eq!(stopped.try_recv().unwrap(), 0);
    assert!(tx.is_closed());
    assert!(exited.fired());
}

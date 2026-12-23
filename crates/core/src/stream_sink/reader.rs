//! Ring memory of the library's own, and the consumer that reads it, for hosts
//! that do not bring shared memory and a reader of their own.

use super::*;
use std::sync::Arc;

/// A record, lent until the reader moves past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkRecord<'a> {
    pub kind: RecordType,
    pub timestamp_ns: u64,
    pub stream_offset: u64,
    pub aux: u32,
    pub payload: &'a [u8],
}

/// The ring's memory. Words of atomics, so that both ends may hold it.
struct SinkMemory(Box<[AtomicU64]>);

impl SinkMemory {
    fn base(&self) -> *mut u8 {
        self.0.as_ptr().cast_mut().cast()
    }
}

/// The one consumer of a ring.
pub struct SinkReader {
    memory: Arc<SinkMemory>,
    data_capacity: u32,
    /// The consumer's cursor; the ring has a published copy.
    head: u32,
    ended: bool,
}

impl SinkReader {
    /// A ring in memory of its own, and its consumer. The memory lasts until
    /// both the reader and what is returned last, which the writing task
    /// keeps, are dropped.
    #[expect(unsafe_code, reason = "init over memory allocated right here")]
    pub fn with_ring(
        options: &ResolvedSinkOptions,
    ) -> Result<(Self, SinkRing, impl Send + Sync + use<>), String> {
        let data_capacity = options.data_capacity;
        // Its size is to be allocated, so ask first, about any memory.
        SinkRing::validate_layout(8, usize::MAX, data_capacity)?;
        let len = DATA_OFFSET + data_capacity as usize;
        let words = std::iter::repeat_with(|| AtomicU64::new(0)).take(len / 8);
        let memory = Arc::new(SinkMemory(words.collect()));
        // SAFETY: `len` bytes, 8-aligned, written through atomics' interior.
        // The writer keeps the memory with the returned guard, and this is the
        // only ring over it.
        let ring = unsafe {
            SinkRing::init(
                memory.base(),
                len,
                data_capacity,
                options.flags,
                options.mode,
            )
        }?;
        let kept = Arc::clone(&memory);
        let reader = Self {
            memory,
            data_capacity,
            head: 0,
            ended: false,
        };
        Ok((reader, ring, kept))
    }

    #[expect(unsafe_code, reason = "a word of the reader's own memory")]
    fn word(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: the offsets are header words inside the allocation.
        let word = unsafe { self.memory.base().add(offset) }.cast::<AtomicU32>();
        // SAFETY: in bounds and aligned as above, and only accessed atomically.
        unsafe { &*word }
    }

    fn move_head(&mut self, by: u32) {
        self.head = self.head.wrapping_add(by);
        self.word(OFF_HEAD).store(self.head, Ordering::Release);
    }

    /// The bytes from the head on that the producer published, up to the end
    /// of the ring.
    #[expect(unsafe_code, reason = "a view of the published part of the ring")]
    fn published(&self) -> &[u8] {
        let published = self
            .word(OFF_TAIL)
            .load(Ordering::Acquire)
            .wrapping_sub(self.head);
        let at = self.head & (self.data_capacity - 1);
        let len = published.min(self.data_capacity - at) as usize;
        // SAFETY: `at` is below the capacity, so inside the allocation.
        let from = unsafe { self.memory.base().add(DATA_OFFSET + at as usize) };
        // SAFETY: `len` ends at the ring's end at most. The producer wrote
        // these bytes before it published them and leaves them alone until
        // the head passes them, which takes `&mut self`.
        unsafe { std::slice::from_raw_parts(from, len) }
    }

    /// The next record, the same one until [`Self::advance`]. It also tells a
    /// producer that waits for room that somebody reads. The record of the
    /// stream's end is the last.
    pub fn peek(&mut self) -> Option<SinkRecord<'_>> {
        self.word(OFF_HEARTBEAT).fetch_add(1, Ordering::Relaxed);
        // Each look may find more than the last, a wrap included.
        let kind = loop {
            match self.stored()? {
                (RecordType::Wrap, stored) => self.move_head(stored),
                (kind, _) => break kind,
            }
        };
        let record = self.published();
        let u32_at = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| record[at + i]));
        let u64_at = |at: usize| u64::from_le_bytes(std::array::from_fn(|i| record[at + i]));
        let payload = RECORD_HEADER_BYTES..RECORD_HEADER_BYTES + u32_at(24) as usize;
        Some(SinkRecord {
            kind,
            timestamp_ns: u64_at(8),
            stream_offset: u64_at(16),
            aux: u32_at(28),
            payload: &record[payload],
        })
    }

    /// Kind and stored length of the record at the head.
    fn stored(&self) -> Option<(RecordType, u32)> {
        let header = self.published().first_chunk::<RECORD_HEADER_BYTES>()?;
        let stored = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        Some((RecordType::from_wire(header[4])?, stored))
    }

    /// Gives the record of the last [`Self::peek`] back to the ring. False if
    /// there is none.
    pub fn advance(&mut self) -> bool {
        let Some((kind, stored)) = self.stored() else {
            return false;
        };
        if kind == RecordType::Wrap {
            return false;
        }
        self.ended |= kind.is_terminal();
        self.move_head(stored);
        true
    }

    /// Whether the record of the stream's end was read.
    pub fn is_ended(&self) -> bool {
        self.ended
    }

    /// Records and bytes a full ring dropped, and the most bytes it held.
    pub fn losses(&self) -> (u64, u64, u32) {
        let word = |offset: usize| self.memory.0[offset / 8].load(Ordering::Relaxed);
        (
            word(OFF_DROPPED_RECORDS),
            word(OFF_DROPPED_BYTES),
            self.word(OFF_HIGH_WATER).load(Ordering::Relaxed),
        )
    }
}

#[test]
fn the_reader_gets_every_record_whole_and_in_order() {
    let options = ResolvedSinkOptions {
        data_capacity: MIN_DATA_CAPACITY,
        flags: 0,
        mode: OverflowMode::Block,
        clock: SinkClock::Monotonic,
        framing: None,
        backpressure_timeout: std::time::Duration::from_secs(1),
        idle_timeout: None,
    };
    let (mut reader, mut ring, _memory) = SinkReader::with_ring(&options).unwrap();
    let bytes: Vec<u8> = (0..=255).collect();
    let mut sent = 0usize;
    let mut read = 0usize;
    // Sizes and bursts that share no factor, so that records end everywhere.
    let len = |at: usize| (at * 37) % (max_payload_bytes(MIN_DATA_CAPACITY) + 1);
    while read < 5_000 {
        for _ in 0..=read % 7 {
            let payload = &bytes[..len(sent)];
            if ring.push(RecordType::Data, sent as u64, 3, payload) != PushOutcome::Written {
                break;
            }
            sent += 1;
        }
        for _ in 0..=read % 5 {
            let Some(record) = reader.peek() else { break };
            assert_eq!(record.timestamp_ns, read as u64);
            assert_eq!(record.payload, &bytes[..len(read)]);
            assert!(reader.advance());
            read += 1;
        }
    }
    while reader.advance() || reader.peek().is_some() {}
    assert!(ring.push_terminal(RecordType::Reset, 1, 2, b"", 77));
    let last = reader.peek().unwrap();
    assert_eq!((last.kind, last.aux), (RecordType::Reset, 77));
    assert!(!reader.is_ended());
    assert!(reader.advance());
    assert!(reader.is_ended() && reader.peek().is_none() && !reader.advance());
}

/// The ring's end may come up between any two looks at it.
#[test]
fn a_reader_that_keeps_up_never_sees_where_the_ring_wraps() {
    const RECORDS: u64 = 300_000;
    let options = ResolvedSinkOptions {
        data_capacity: MIN_DATA_CAPACITY,
        flags: 0,
        mode: OverflowMode::Block,
        clock: SinkClock::Monotonic,
        framing: None,
        backpressure_timeout: std::time::Duration::from_secs(1),
        idle_timeout: None,
    };
    let (mut reader, mut ring, _memory) = SinkReader::with_ring(&options).unwrap();
    // Every few records one does not fit before the end.
    let payload = vec![7u8; max_payload_bytes(MIN_DATA_CAPACITY) - 30];
    let read = std::sync::atomic::AtomicU64::new(0);
    let wrong = std::thread::scope(|scope| {
        scope.spawn(|| {
            for at in 0..RECORDS {
                // The reader waits at the head when this one comes.
                while read.load(Ordering::Acquire) < at {
                    std::hint::spin_loop();
                }
                ring.push(RecordType::Data, at, 0, &payload);
            }
        });
        let mut wrong = None;
        for at in 0..RECORDS {
            let record = loop {
                if let Some(record) = reader.peek() {
                    break (record.kind, record.timestamp_ns);
                }
            };
            if record != (RecordType::Data, at) || !reader.advance() {
                wrong = Some((at, record));
                break;
            }
            read.store(at + 1, Ordering::Release);
        }
        read.store(RECORDS, Ordering::Release);
        wrong
    });
    assert_eq!(wrong, None);
}

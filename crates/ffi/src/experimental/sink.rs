//! The stream sink: a stream read ahead into a ring, taken without copies.

use crate::config::{WT_DEFAULT, given};
use crate::fault::{Fault, WT_E_QUEUE_CLOSED, WT_E_WOULD_BLOCK, explained, init, wt_error};
use crate::handles;
use crate::raw::{self, Out, export, flag, required};
use crate::stream::{core_of, wt_stream};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use webtransport_core::session_handle::StreamSink;
use webtransport_core::stream_sink::{FramingConfig, OverflowMode, SinkClock, SinkOptions};

/// A stream being read into a ring.
pub type wt_experimental_sink = u64;

/// Bytes as they came.
pub const WT_SINK_DATA: u32 = 1;
/// One message, with its header, when framing is on.
pub const WT_SINK_MESSAGE: u32 = 2;
/// The peer finished the stream.
pub const WT_SINK_EOF: u32 = 3;
/// The sink failed; `data` is the name of the error.
pub const WT_SINK_ERROR: u32 = 4;
/// The peer reset the stream; `aux` is its code.
pub const WT_SINK_RESET: u32 = 5;
/// Records were dropped here because the ring was full; `aux` is how many.
pub const WT_SINK_DROPPED: u32 = 7;

/// How a stream is read into the ring.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_experimental_sink_options {
    pub struct_size: u32,
    /// The size of the ring: a power of two from 64 KiB to 1 GiB.
    pub capacity: u32,
    /// 1 drops new records while the ring is full; 0 slows the sender down.
    pub drop_newest: u8,
    /// 1 stamps records with the time of day; 0 with a clock that only runs
    /// forward.
    pub wall_clock: u8,
    /// 1 cuts the stream into messages by a length in their header, which the
    /// fields below describe.
    pub framing: u8,
    pub length_big_endian: u8,
    /// 1 if the length counts the header too.
    pub length_includes_header: u8,
    /// 1, 2, 4 or 8.
    pub length_width: u8,
    pub header_size: u8,
    pub length_offset: u8,
    pub max_message_size: u32,
    pub reserved: u32,
    /// How long a full ring nobody reads is waited for.
    pub backpressure_timeout_ms: u64,
    /// Ends a dropping sink nobody reads. `WT_DEFAULT` is never.
    pub idle_timeout_ms: u64,
}

impl wt_experimental_sink_options {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        capacity: 4 * 1024 * 1024,
        drop_newest: 0,
        wall_clock: 0,
        framing: 0,
        length_big_endian: 0,
        length_includes_header: 1,
        length_width: 4,
        header_size: 4,
        length_offset: 0,
        max_message_size: 64 * 1024,
        reserved: 0,
        backpressure_timeout_ms: WT_DEFAULT,
        idle_timeout_ms: WT_DEFAULT,
    };

    /// # Safety
    /// `from` is null or what the header says it is.
    unsafe fn read(from: *const Self) -> Result<SinkOptions, Fault> {
        let own = if from.is_null() {
            Self::DEFAULT
        } else {
            // SAFETY: the same contract, and the struct starts with its size.
            unsafe { raw::config(from, Self::DEFAULT) }?
        };
        let framing = flag(own.framing, "framing")?.then_some(FramingConfig {
            header_bytes: own.header_size.into(),
            length_offset: own.length_offset.into(),
            length_width: own.length_width.into(),
            little_endian: !flag(own.length_big_endian, "length_big_endian")?,
            length_includes_header: flag(own.length_includes_header, "length_includes_header")?,
            max_frame_bytes: own.max_message_size as usize,
        });
        Ok(SinkOptions {
            data_capacity: own.capacity,
            mode: if flag(own.drop_newest, "drop_newest")? {
                OverflowMode::DropNewest
            } else {
                OverflowMode::Block
            },
            clock: if flag(own.wall_clock, "wall_clock")? {
                SinkClock::Wall
            } else {
                SinkClock::Monotonic
            },
            framing,
            backpressure_timeout: given(own.backpressure_timeout_ms).map(Duration::from_millis),
            idle_timeout: given(own.idle_timeout_ms).map(Duration::from_millis),
        })
    }
}

/// One record, lent until the sink is advanced or released.
#[repr(C)]
pub struct wt_experimental_sink_record {
    /// A `WT_SINK_` value.
    pub kind: u32,
    pub aux: u32,
    /// When the bytes were read, in nanoseconds of the clock that was chosen.
    pub timestamp_ns: u64,
    /// Where in the stream the record begins.
    pub stream_offset: u64,
    pub data: *const u8,
    pub data_len: usize,
}

/// What a sink did so far.
#[repr(C)]
#[derive(Default)]
pub struct wt_experimental_sink_stats {
    pub bytes_in: u64,
    pub records: u64,
    pub dropped_records: u64,
    pub dropped_bytes: u64,
    /// Bytes of a message that is not whole yet.
    pub partial_bytes: u64,
    /// The most bytes the ring held.
    pub high_water: u64,
    /// Both clocks when the sink was opened, in nanoseconds.
    pub monotonic_anchor_ns: u64,
    pub wall_anchor_ns: u64,
}

type SinkObject = Mutex<StreamSink>;

export! {
    /// Fills in the defaults: a ring of 4 MiB that loses nothing.
    fn wt_experimental_sink_options_init(options: Out<'_, wt_experimental_sink_options>) -> () {
        init(options, wt_experimental_sink_options::DEFAULT);
    }

    /// Reads the stream into a ring from now on; `wt_stream_read` is refused
    /// then. A sink cannot be opened while a read is pending, or after one was
    /// cancelled. Null options are the defaults. The sink keeps the stream
    /// open until it is released too.
    fn wt_experimental_stream_open_sink(stream: wt_stream, options: *const wt_experimental_sink_options, sink: Out<'_, wt_experimental_sink>, error: Out<'_, wt_error>) {
        explained(error, || {
            let sink = required(sink)?;
            // SAFETY: the header's contract for `options`.
            let options = unsafe { wt_experimental_sink_options::read(options) }?;
            let opened = core_of(stream)?.open_sink(&options)?;
            sink.write(handles::insert(Arc::new(SinkObject::new(opened))));
            Ok(())
        })
    }

    /// The next record, the same one until `wt_experimental_sink_advance`.
    /// `WT_E_WOULD_BLOCK` if there is none yet, `WT_E_QUEUE_CLOSED` after the
    /// last, which is of kind EOF, ERROR or RESET. Ask again at least every
    /// second or so: a sink nobody asks is ended when its ring stays full.
    fn wt_experimental_sink_peek(sink: wt_experimental_sink, record: Out<'_, wt_experimental_sink_record>) {
        let to = required(record)?;
        let sink = handles::get::<SinkObject>(sink)?;
        let reader = &mut sink.lock().reader;
        let ended = reader.is_ended();
        let Some(record) = reader.peek() else {
            return Err(Fault::bare(if ended { WT_E_QUEUE_CLOSED } else { WT_E_WOULD_BLOCK }));
        };
        to.write(wt_experimental_sink_record {
            kind: record.kind as u32,
            aux: record.aux,
            timestamp_ns: record.timestamp_ns,
            stream_offset: record.stream_offset,
            data: record.payload.as_ptr(),
            data_len: record.payload.len(),
        });
        Ok(())
    }

    /// Gives the record of the last peek back to the ring.
    /// `WT_E_WOULD_BLOCK` if there is none.
    fn wt_experimental_sink_advance(sink: wt_experimental_sink) {
        let sink = handles::get::<SinkObject>(sink)?;
        let moved = sink.lock().reader.advance();
        if moved { Ok(()) } else { Err(Fault::bare(WT_E_WOULD_BLOCK)) }
    }

    /// Fills `size` bytes of `out`, which is `sizeof *out`.
    fn wt_experimental_sink_get_stats(sink: wt_experimental_sink, out: *mut wt_experimental_sink_stats, size: usize) {
        let sink = handles::get::<SinkObject>(sink)?;
        let sink = sink.lock();
        let (dropped_records, dropped_bytes, high_water) = sink.reader.losses();
        let task = sink.stats();
        let stats = wt_experimental_sink_stats {
            bytes_in: task.map_or(0, |task| task.bytes_in),
            records: task.map_or(0, |task| task.records),
            dropped_records,
            dropped_bytes,
            partial_bytes: task.map_or(0, |task| task.pending_partial_bytes),
            high_water: high_water.into(),
            monotonic_anchor_ns: sink.opened.monotonic_anchor_ns,
            wall_anchor_ns: sink.opened.wall_anchor_ns,
        };
        // SAFETY: the header's contract for `out`.
        unsafe { raw::write_sized(out, size, stats) }
    }

    /// Stops the reading and frees the ring. 0 is fine.
    fn wt_experimental_sink_release(sink: wt_experimental_sink) {
        handles::release::<SinkObject>(sink)
    }
}

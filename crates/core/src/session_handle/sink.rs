//! A native read sink over a [`Stream`], in memory of the library's own.

use super::streams::{Ends, Stream, wrong_direction};
use crate::client_stream::{SinkLease, sink_stats_of};
use crate::error::{WtError, WtResult};
use crate::stream_sink::{SinkOpened, SinkOptions, SinkReader, SinkStats};
use std::sync::Arc;

/// Reads a stream on its own task into a ring and lends the records from
/// there. Dropping it stops the reading.
pub struct StreamSink {
    stream: Arc<Stream>,
    pub reader: SinkReader,
    pub opened: SinkOpened,
}

impl Stream {
    /// Hands the receiving side to a sink; reads of the stream are refused
    /// from then on. It is refused if a read is pending, was given up or left something.
    pub fn open_sink(self: &Arc<Self>, options: &SinkOptions) -> WtResult<StreamSink> {
        if self.reading.is_begun() {
            return Err(WtError::exact("E_SINK_READ_ACTIVE"));
        }
        let mut reader = None;
        let lend = |options: &_, _: &_| {
            let (own, ring, memory) = SinkReader::with_ring(options)?;
            reader = Some(own);
            let on_exit = move || drop(memory);
            Ok(SinkLease { ring, on_exit })
        };
        let opened = match &self.ends {
            Ends::Both(stream) => stream.open_sink(options, lend),
            Ends::Receive(stream) => stream.open_sink(options, lend),
            Ends::Send(_) => return Err(wrong_direction("receive")),
        }
        .map_err(WtError::exact)?;
        let reader = reader.ok_or_else(|| WtError::exact("E_INTERNAL: a sink without a ring"))?;
        Ok(StreamSink {
            stream: Arc::clone(self),
            reader,
            opened,
        })
    }
}

impl StreamSink {
    pub fn stats(&self) -> Option<SinkStats> {
        match &self.stream.ends {
            Ends::Both(stream) => sink_stats_of(&stream.sink),
            Ends::Receive(stream) => sink_stats_of(&stream.sink),
            Ends::Send(_) => None,
        }
    }
}

impl Drop for StreamSink {
    fn drop(&mut self) {
        match &self.stream.ends {
            Ends::Both(stream) => stream.sink_close_begin_inner(),
            Ends::Receive(stream) => stream.sink_close_begin_inner(),
            Ends::Send(_) => false,
        };
    }
}

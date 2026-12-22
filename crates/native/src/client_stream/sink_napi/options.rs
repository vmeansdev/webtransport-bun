//! The sink's option and result objects as JavaScript sees them.

use crate::stream_sink::{
    FramingConfig, OverflowMode, SinkClock, SinkOpened, SinkOptions, SinkStats,
};
use napi_derive::napi;
use std::time::Duration;

#[napi(object)]
pub struct StreamSinkFramingOptions {
    pub header_bytes: u32,
    pub length_offset: u32,
    pub length_width: u32,
    /// Default little-endian.
    pub big_endian: Option<bool>,
    /// Default true.
    pub length_includes_header: Option<bool>,
    pub max_frame_bytes: u32,
}

#[napi(object)]
pub struct NativeStreamSinkOptions {
    /// Bytes in the data region; the SAB must hold DATA_OFFSET + this.
    pub data_capacity: u32,
    /// Default false (block: lossless, sender throttles).
    pub drop_newest: Option<bool>,
    /// Default false (monotonic clock).
    pub wall_clock: Option<bool>,
    pub framing: Option<StreamSinkFramingOptions>,
    pub backpressure_timeout_ms: Option<f64>,
    /// Drop-newest liveness deadline; absent/0 = never.
    pub idle_timeout_ms: Option<f64>,
}

#[napi(object)]
pub struct StreamSinkOpenInfo {
    pub data_capacity: u32,
    pub flags: u32,
    /// (monotonic, wall) sampled at the same instant, in microseconds, so a
    /// consumer can map monotonic record stamps into wall time.
    pub monotonic_anchor_us: f64,
    pub wall_anchor_us: f64,
}

#[napi(object)]
pub struct StreamSinkStatsSnapshot {
    pub bytes_in: f64,
    pub records: f64,
    pub pending_partial_bytes: f64,
    /// TASK_* constant; ring-header words (drops, high water, state) are read
    /// by the TS side directly from the SharedArrayBuffer.
    pub task_state: u32,
    pub exited: bool,
}

/// Zero, a negative number and NaN all mean "not set".
fn timeout(ms: Option<f64>) -> Option<Duration> {
    ms.filter(|ms| *ms > 0.0)
        .map(|ms| Duration::from_millis(ms as u64))
}

impl From<NativeStreamSinkOptions> for SinkOptions {
    fn from(options: NativeStreamSinkOptions) -> Self {
        Self {
            data_capacity: options.data_capacity,
            mode: if options.drop_newest.unwrap_or(false) {
                OverflowMode::DropNewest
            } else {
                OverflowMode::Block
            },
            clock: if options.wall_clock.unwrap_or(false) {
                SinkClock::Wall
            } else {
                SinkClock::Monotonic
            },
            framing: options.framing.map(|framing| FramingConfig {
                header_bytes: framing.header_bytes as usize,
                length_offset: framing.length_offset as usize,
                length_width: framing.length_width as usize,
                little_endian: !framing.big_endian.unwrap_or(false),
                length_includes_header: framing.length_includes_header.unwrap_or(true),
                max_frame_bytes: framing.max_frame_bytes as usize,
            }),
            backpressure_timeout: timeout(options.backpressure_timeout_ms),
            idle_timeout: timeout(options.idle_timeout_ms),
        }
    }
}

impl From<SinkOpened> for StreamSinkOpenInfo {
    fn from(opened: SinkOpened) -> Self {
        Self {
            data_capacity: opened.data_capacity,
            flags: opened.flags,
            monotonic_anchor_us: opened.monotonic_anchor_ns as f64 / 1000.0,
            wall_anchor_us: opened.wall_anchor_ns as f64 / 1000.0,
        }
    }
}

impl From<SinkStats> for StreamSinkStatsSnapshot {
    fn from(stats: SinkStats) -> Self {
        Self {
            bytes_in: stats.bytes_in as f64,
            records: stats.records as f64,
            pending_partial_bytes: stats.pending_partial_bytes as f64,
            task_state: stats.task_state,
            exited: stats.exited,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unset() -> NativeStreamSinkOptions {
        NativeStreamSinkOptions {
            data_capacity: 65_536,
            drop_newest: None,
            wall_clock: None,
            framing: None,
            backpressure_timeout_ms: None,
            idle_timeout_ms: None,
        }
    }

    #[test]
    fn an_option_left_out_takes_its_documented_default() {
        let options = SinkOptions::from(NativeStreamSinkOptions {
            framing: Some(StreamSinkFramingOptions {
                header_bytes: 4,
                length_offset: 0,
                length_width: 4,
                big_endian: None,
                length_includes_header: None,
                max_frame_bytes: 64,
            }),
            ..unset()
        });
        assert_eq!(options.mode, OverflowMode::Block);
        assert_eq!(options.clock, SinkClock::Monotonic);
        let framing = options.framing.expect("framing");
        assert!(framing.little_endian && framing.length_includes_header);
    }

    #[test]
    fn a_timeout_that_is_not_positive_is_not_set() {
        for ms in [None, Some(0.0), Some(-1.0), Some(f64::NAN)] {
            let options = SinkOptions::from(NativeStreamSinkOptions {
                backpressure_timeout_ms: ms,
                idle_timeout_ms: ms,
                ..unset()
            });
            assert_eq!(options.backpressure_timeout, None, "{ms:?}");
            assert_eq!(options.idle_timeout, None, "{ms:?}");
        }
        assert_eq!(timeout(Some(250.0)), Some(Duration::from_millis(250)));
    }
}

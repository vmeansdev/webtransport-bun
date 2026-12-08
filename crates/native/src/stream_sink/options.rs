//! N-API option structs and validation for native stream sinks.

use super::*;

/// Product floor for the data region: the structural minimum admits tiny
/// test rings, but a product sink below 64 KiB cannot absorb even one
/// scheduling hiccup at latency-critical rates.
pub const PRODUCT_MIN_DATA_CAPACITY: u32 = 64 * 1024;
pub const DEFAULT_BACKPRESSURE_TIMEOUT_MS: f64 = 5000.0;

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

pub struct ResolvedSinkOptions {
    pub data_capacity: u32,
    pub flags: u32,
    pub mode: OverflowMode,
    pub clock: SinkClock,
    pub framing: Option<FramingConfig>,
    pub backpressure_timeout: std::time::Duration,
    pub idle_timeout: Option<std::time::Duration>,
}

pub fn resolve_sink_options(
    options: &NativeStreamSinkOptions,
) -> std::result::Result<ResolvedSinkOptions, String> {
    if options.data_capacity < PRODUCT_MIN_DATA_CAPACITY {
        return Err(format!(
            "E_SINK_BAD_OPTIONS: ring data capacity {} is below the {} byte product minimum",
            options.data_capacity, PRODUCT_MIN_DATA_CAPACITY
        ));
    }
    let mode = if options.drop_newest.unwrap_or(false) {
        OverflowMode::DropNewest
    } else {
        OverflowMode::Block
    };
    let clock = if options.wall_clock.unwrap_or(false) {
        SinkClock::Wall
    } else {
        SinkClock::Monotonic
    };
    let framing = match &options.framing {
        None => None,
        Some(framing) => {
            let config = FramingConfig {
                header_bytes: framing.header_bytes as usize,
                length_offset: framing.length_offset as usize,
                length_width: framing.length_width as usize,
                little_endian: !framing.big_endian.unwrap_or(false),
                length_includes_header: framing.length_includes_header.unwrap_or(true),
                max_frame_bytes: framing.max_frame_bytes as usize,
            };
            config.validate()?;
            if framing.max_frame_bytes as usize > max_payload_bytes(options.data_capacity) {
                return Err(format!(
                    "E_SINK_BAD_OPTIONS: maxFrameBytes {} exceeds the {} byte cap for this ring",
                    framing.max_frame_bytes,
                    max_payload_bytes(options.data_capacity)
                ));
            }
            Some(config)
        }
    };
    let mut flags = 0u32;
    if framing.is_some() {
        flags |= FLAG_FRAMING;
    }
    if mode == OverflowMode::DropNewest {
        flags |= FLAG_DROP_NEWEST;
    }
    if clock == SinkClock::Wall {
        flags |= FLAG_CLOCK_WALL;
    }
    let backpressure_ms = options
        .backpressure_timeout_ms
        .filter(|ms| *ms > 0.0)
        .unwrap_or(DEFAULT_BACKPRESSURE_TIMEOUT_MS);
    let idle_timeout = options
        .idle_timeout_ms
        .filter(|ms| *ms > 0.0)
        .map(|ms| std::time::Duration::from_millis(ms as u64));
    Ok(ResolvedSinkOptions {
        data_capacity: options.data_capacity,
        flags,
        mode,
        clock,
        framing,
        backpressure_timeout: std::time::Duration::from_millis(backpressure_ms as u64),
        idle_timeout,
    })
}

// ---------------------------------------------------------------------------
// Tests: reference consumer, properties, golden vectors
// ---------------------------------------------------------------------------

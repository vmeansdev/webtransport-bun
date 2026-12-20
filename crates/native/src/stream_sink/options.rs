//! N-API option structs and validation for native stream sinks.

use super::*;

/// Product floor for the data region: the structural minimum admits tiny
/// test rings, but a product sink below 64 KiB cannot absorb even one
/// scheduling hiccup at latency-critical rates.
pub(crate) const PRODUCT_MIN_DATA_CAPACITY: u32 = 64 * 1024;
pub(crate) const DEFAULT_BACKPRESSURE_TIMEOUT_MS: f64 = 5000.0;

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
    pub framing: Option<ValidFraming>,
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
            }
            .validate()?;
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

#[test]
fn sink_options_pin_the_wire_flags_and_frame_capacity() {
    let mut opts = NativeStreamSinkOptions {
        data_capacity: 65_536,
        drop_newest: None,
        wall_clock: None,
        framing: None,
        backpressure_timeout_ms: None,
        idle_timeout_ms: None,
    };
    let defaults = resolve_sink_options(&opts).unwrap();
    assert_eq!(
        (defaults.mode, defaults.clock, defaults.flags),
        (OverflowMode::Block, SinkClock::Monotonic, 0)
    );
    // RFC §4 reserves a 32-byte record header within a quarter-ring record.
    let cap = 65_536 / 4 - 32;
    opts.framing = Some(StreamSinkFramingOptions {
        header_bytes: 4,
        length_offset: 0,
        length_width: 4,
        big_endian: None,
        length_includes_header: None,
        max_frame_bytes: cap,
    });
    let framed = resolve_sink_options(&opts).unwrap();
    assert_eq!(framed.flags, 1);
    assert_eq!(framed.framing.unwrap().max_frame_bytes(), cap as usize);
    opts.drop_newest = Some(true);
    let loss = resolve_sink_options(&opts).unwrap();
    assert_eq!((loss.mode, loss.flags), (OverflowMode::DropNewest, 3));
    opts.wall_clock = Some(true);
    let wall = resolve_sink_options(&opts).unwrap();
    assert_eq!((wall.clock, wall.flags), (SinkClock::Wall, 7));
    opts.framing.as_mut().unwrap().max_frame_bytes += 1;
    assert_eq!(
        resolve_sink_options(&opts).err().as_deref(),
        Some("E_SINK_BAD_OPTIONS: maxFrameBytes 16353 exceeds the 16352 byte cap for this ring")
    );
}

#[test]
fn invalid_framing_is_refused_at_resolve() {
    let mut opts = NativeStreamSinkOptions {
        data_capacity: 65_536,
        drop_newest: None,
        wall_clock: None,
        framing: Some(StreamSinkFramingOptions {
            header_bytes: 4,
            length_offset: 3,
            length_width: 2,
            big_endian: None,
            length_includes_header: None,
            max_frame_bytes: 64,
        }),
        backpressure_timeout_ms: None,
        idle_timeout_ms: None,
    };
    assert_eq!(
        resolve_sink_options(&opts).err().as_deref(),
        Some("E_SINK_BAD_OPTIONS: framing length field does not fit in the header"),
        "a length field past the header must be refused at open"
    );
    let framing = opts.framing.as_mut().unwrap();
    framing.length_offset = 2;
    assert_eq!(
        resolve_sink_options(&opts)
            .unwrap()
            .framing
            .map(|framing| framing.max_frame_bytes()),
        Some(64)
    );
}

//! What a stream sink is asked for, and the checks an open makes of it.

use super::*;
use std::time::Duration;

/// Product floor for the data region: the structural minimum admits tiny
/// test rings, but a product sink below 64 KiB cannot absorb even one
/// scheduling hiccup at latency-critical rates.
pub(crate) const PRODUCT_MIN_DATA_CAPACITY: u32 = 64 * 1024;
pub(crate) const DEFAULT_BACKPRESSURE_TIMEOUT: Duration = Duration::from_secs(5);

/// What an application asks of a sink. The host's binding fills the defaults
/// of whatever it left out.
#[derive(Clone, Copy, Debug)]
pub struct SinkOptions {
    /// Bytes in the data region; the memory must hold DATA_OFFSET + this.
    pub data_capacity: u32,
    pub mode: OverflowMode,
    pub clock: SinkClock,
    pub framing: Option<FramingConfig>,
    /// None takes the default.
    pub backpressure_timeout: Option<Duration>,
    /// Drop-newest liveness deadline; None is never.
    pub idle_timeout: Option<Duration>,
}

/// What a consumer needs to read a ring that was just opened.
#[derive(Clone, Copy, Debug)]
pub struct SinkOpened {
    pub data_capacity: u32,
    pub flags: u32,
    /// Both clocks at the same instant, so a consumer can map monotonic
    /// record stamps into wall time.
    pub monotonic_anchor_ns: u64,
    pub wall_anchor_ns: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct SinkStats {
    pub bytes_in: u64,
    pub records: u64,
    pub pending_partial_bytes: u64,
    /// TASK_* constant. Drops, high water and state are in the ring header.
    pub task_state: u32,
    pub exited: bool,
}

pub struct ResolvedSinkOptions {
    pub data_capacity: u32,
    pub flags: u32,
    pub mode: OverflowMode,
    pub clock: SinkClock,
    pub framing: Option<ValidFraming>,
    pub backpressure_timeout: Duration,
    pub idle_timeout: Option<Duration>,
}

pub fn resolve_sink_options(options: &SinkOptions) -> Result<ResolvedSinkOptions, String> {
    let SinkOptions {
        data_capacity,
        mode,
        clock,
        ..
    } = *options;
    if data_capacity < PRODUCT_MIN_DATA_CAPACITY {
        return Err(format!(
            "E_SINK_BAD_OPTIONS: ring data capacity {data_capacity} is below the {PRODUCT_MIN_DATA_CAPACITY} byte product minimum"
        ));
    }
    let framing = match options.framing {
        None => None,
        Some(config) => {
            let max_frame_bytes = config.max_frame_bytes;
            let valid = config.validate()?;
            let cap = max_payload_bytes(data_capacity);
            if max_frame_bytes > cap {
                return Err(format!(
                    "E_SINK_BAD_OPTIONS: maxFrameBytes {max_frame_bytes} exceeds the {cap} byte cap for this ring"
                ));
            }
            Some(valid)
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
    Ok(ResolvedSinkOptions {
        data_capacity,
        flags,
        mode,
        clock,
        framing,
        backpressure_timeout: options
            .backpressure_timeout
            .unwrap_or(DEFAULT_BACKPRESSURE_TIMEOUT),
        idle_timeout: options.idle_timeout,
    })
}

#[test]
fn sink_options_pin_the_wire_flags_and_frame_capacity() {
    let mut opts = SinkOptions {
        data_capacity: 65_536,
        mode: OverflowMode::Block,
        clock: SinkClock::Monotonic,
        framing: None,
        backpressure_timeout: None,
        idle_timeout: None,
    };
    let defaults = resolve_sink_options(&opts).unwrap();
    assert_eq!(
        (defaults.mode, defaults.clock, defaults.flags),
        (OverflowMode::Block, SinkClock::Monotonic, 0)
    );
    assert_eq!(defaults.backpressure_timeout, Duration::from_secs(5));
    assert_eq!(defaults.idle_timeout, None);
    // RFC §4 reserves a 32-byte record header within a quarter-ring record.
    let cap = 65_536 / 4 - 32;
    opts.framing = Some(FramingConfig {
        header_bytes: 4,
        length_offset: 0,
        length_width: 4,
        little_endian: true,
        length_includes_header: true,
        max_frame_bytes: cap,
    });
    let framed = resolve_sink_options(&opts).unwrap();
    assert_eq!(framed.flags, 1);
    assert_eq!(framed.framing.unwrap().max_frame_bytes(), cap);
    opts.mode = OverflowMode::DropNewest;
    let loss = resolve_sink_options(&opts).unwrap();
    assert_eq!((loss.mode, loss.flags), (OverflowMode::DropNewest, 3));
    opts.clock = SinkClock::Wall;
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
    let mut opts = SinkOptions {
        data_capacity: 65_536,
        mode: OverflowMode::Block,
        clock: SinkClock::Monotonic,
        framing: Some(FramingConfig {
            header_bytes: 4,
            length_offset: 3,
            length_width: 2,
            little_endian: true,
            length_includes_header: true,
            max_frame_bytes: 64,
        }),
        backpressure_timeout: None,
        idle_timeout: None,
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

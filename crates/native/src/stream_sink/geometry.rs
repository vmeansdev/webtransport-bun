//! Geometry has no access to the caller's backing pointer.
#![forbid(unsafe_code)]

use super::{SinkRing, DATA_OFFSET, MAX_DATA_CAPACITY, MIN_DATA_CAPACITY};

impl SinkRing {
    /// Decide whether the declared geometry is usable before touching the buffer.
    /// The caller still owns the allocation and lifetime checks required by init.
    pub(super) fn validate_layout(
        address: usize,
        len: usize,
        data_capacity: u32,
    ) -> Result<(), String> {
        if address == 0 || !address.is_multiple_of(8) {
            return Err("E_SINK_BAD_BUFFER: backing store is not 8-aligned".to_string());
        }
        if !data_capacity.is_power_of_two()
            || !(MIN_DATA_CAPACITY..=MAX_DATA_CAPACITY).contains(&data_capacity)
        {
            return Err(format!(
                "E_SINK_BAD_OPTIONS: data capacity {data_capacity} must be a power of two in [{MIN_DATA_CAPACITY}, {MAX_DATA_CAPACITY}]"
            ));
        }
        if len < DATA_OFFSET + data_capacity as usize {
            return Err(format!(
                "E_SINK_BAD_BUFFER: buffer holds {len} bytes, layout needs {}",
                DATA_OFFSET + data_capacity as usize
            ));
        }
        Ok(())
    }
}

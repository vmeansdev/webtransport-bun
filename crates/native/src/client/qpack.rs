//! QPACK dynamic-table capacity option, shared by server and client options.

use crate::error::WtResult;
use crate::options_json::{bool_field, invalid_argument};

/// Hard cap on the advertised QPACK dynamic-table capacity, mirroring the
/// fork's `MAX_QPACK_TABLE_CAPACITY` (64 KiB). We clamp here too so a bogus
/// option never reaches the builder.
pub(crate) const MAX_QPACK_TABLE_CAPACITY: u64 = 65_536;

/// Capacity the `enableDynamicQpack` boolean preset expands to. Deliberately
/// diverges from the wasm backend's blocked-streams default: native never
/// advertises blocked_streams > 0 (the fork hardcodes it to 0), so the preset
/// is capacity-only.
pub(crate) const QPACK_DYNAMIC_PRESET_CAPACITY: u64 = 4096;

/// Resolve the QPACK dynamic-table capacity to advertise from server/client
/// options. `qpackMaxTableCapacity` (a number) wins when present — including an
/// explicit `0` to force static-only — otherwise the `enableDynamicQpack`
/// boolean expands to the preset. Absent both, the result is `0` (static-only,
/// unchanged wire behavior). The value is clamped to
/// [`MAX_QPACK_TABLE_CAPACITY`]. `qpackBlockedStreams` is intentionally not a
/// settable option: the fork always advertises zero.
///
/// The public facade rejects null. At the internal JSON boundary null
/// means omitted. Any other supplied value must be a nonnegative integer
/// so a malformed request cannot silently select the dynamic preset.
pub(crate) fn parse_qpack_max_table_capacity(opts: &serde_json::Value) -> WtResult<u64> {
    match opts.get("qpackMaxTableCapacity") {
        Some(serde_json::Value::Null) | None => {}
        Some(value) => {
            let n = value.as_u64().ok_or_else(|| {
                invalid_argument("qpackMaxTableCapacity must be a non-negative integer")
            })?;
            return Ok(n.min(MAX_QPACK_TABLE_CAPACITY));
        }
    }

    if bool_field(opts, "enableDynamicQpack")? {
        return Ok(QPACK_DYNAMIC_PRESET_CAPACITY);
    }

    Ok(0)
}

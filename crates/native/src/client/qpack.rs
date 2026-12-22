//! QPACK dynamic-table capacity option, shared by server and client options.

/// Hard cap on the advertised QPACK dynamic-table capacity, mirroring the
/// fork's `MAX_QPACK_TABLE_CAPACITY` (64 KiB). We clamp here too so a bogus
/// option never reaches the builder.
pub(crate) const MAX_QPACK_TABLE_CAPACITY: u64 = 65_536;

/// Capacity the `enableDynamicQpack` boolean preset expands to. Deliberately
/// diverges from the wasm backend's blocked-streams default: native never
/// advertises blocked_streams > 0 (the fork hardcodes it to 0), so the preset
/// is capacity-only.
pub(crate) const QPACK_DYNAMIC_PRESET_CAPACITY: u64 = 4096;

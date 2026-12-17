pub const STAMP_MAGIC: u16 = 0x4c54; // "LT"
pub const STAMP_VERSION: u16 = 2;
/// Bytes a version-2 stamp needs — what a writer must reserve.
pub const STAMP_BYTES: usize = 36;
/// Bytes a version-1 stamp needs. Still decoded; never written.
pub const STAMP_BYTES_V1: usize = 28;
/// Bytes a version-3 stamp needs. Registered in gate-g6-mmo.md §6.1.
pub const STAMP_BYTES_V3: usize = 48;

pub(super) const OFFSET_INTENDED: usize = 4;
pub(super) const OFFSET_ACTUAL: usize = 12;
pub(super) const OFFSET_SEQUENCE: usize = 20;
pub(super) const OFFSET_ECHO_ACTUAL: usize = 28;
pub(super) const OFFSET_HOLD: usize = 36;
pub(super) const OFFSET_CLASS: usize = 44;

/// Datagram classes (gate-g6-mmo.md §6.1). `MOVE` is zero so a version-1 or
/// version-2 stamp, which carries no class byte, decodes as the unremarkable
/// case rather than as something a G6 rule keys off.
pub const CLASS_MOVE: u8 = 0;
// The v3 vocabulary below is per-bin dead code: every binary includes this
// module via `mod`, and the version-2 bins (load-client) never touch it.
#[allow(
    dead_code,
    reason = "wire classes shared by every probe binary; each sends only some"
)]
pub const CLASS_ACTION: u8 = 1;
#[allow(
    dead_code,
    reason = "wire classes shared by every probe binary; each sends only some"
)]
pub const CLASS_ACK: u8 = 2;
#[allow(
    dead_code,
    reason = "wire classes shared by every probe binary; each sends only some"
)]
pub const CLASS_SNAPSHOT: u8 = 3;
#[allow(
    dead_code,
    reason = "wire classes shared by every probe binary; each sends only some"
)]
pub const CLASS_RAID: u8 = 4;
/// A raid subscriber's one-datagram hello: the server has no path to key a role
/// off, so a receive-only session says what it is once. Not load, and excluded
/// from every rate.
#[allow(
    dead_code,
    reason = "wire classes shared by every probe binary; each sends only some"
)]
pub const CLASS_RAID_JOIN: u8 = 5;

/// Write the 36-byte header in place. The caller owns the padding beyond it.
///
/// `echo_actual` is left zero: it belongs to the server, which writes it into the
/// same payload just before echoing (Amendment 6 of the latency pre-registration).
pub fn write_stamp(buf: &mut [u8], intended_ns: u64, actual_ns: u64, sequence: u64) {
    debug_assert!(buf.len() >= STAMP_BYTES);
    buf[0..2].copy_from_slice(&STAMP_MAGIC.to_le_bytes());
    buf[2..4].copy_from_slice(&STAMP_VERSION.to_le_bytes());
    buf[OFFSET_INTENDED..OFFSET_INTENDED + 8].copy_from_slice(&intended_ns.to_le_bytes());
    buf[OFFSET_ACTUAL..OFFSET_ACTUAL + 8].copy_from_slice(&actual_ns.to_le_bytes());
    buf[OFFSET_SEQUENCE..OFFSET_SEQUENCE + 8].copy_from_slice(&sequence.to_le_bytes());
    buf[OFFSET_ECHO_ACTUAL..OFFSET_ECHO_ACTUAL + 8].copy_from_slice(&0u64.to_le_bytes());
}

/// Write the 48-byte version-3 header in place, for the G6 upstream leg.
///
/// `echo_actual` and `hold_ns` belong to the server and are left zero; `class`
/// is what tells a movement tick from an action the server must acknowledge.
#[allow(
    dead_code,
    reason = "wire classes shared by every probe binary; each sends only some"
)]
pub fn write_stamp_v3(buf: &mut [u8], intended_ns: u64, actual_ns: u64, sequence: u64, class: u8) {
    debug_assert!(buf.len() >= STAMP_BYTES_V3);
    buf[0..2].copy_from_slice(&STAMP_MAGIC.to_le_bytes());
    buf[2..4].copy_from_slice(&3u16.to_le_bytes());
    buf[OFFSET_INTENDED..OFFSET_INTENDED + 8].copy_from_slice(&intended_ns.to_le_bytes());
    buf[OFFSET_ACTUAL..OFFSET_ACTUAL + 8].copy_from_slice(&actual_ns.to_le_bytes());
    buf[OFFSET_SEQUENCE..OFFSET_SEQUENCE + 8].copy_from_slice(&sequence.to_le_bytes());
    buf[OFFSET_ECHO_ACTUAL..OFFSET_ECHO_ACTUAL + 8].copy_from_slice(&0u64.to_le_bytes());
    buf[OFFSET_HOLD..OFFSET_HOLD + 8].copy_from_slice(&0u64.to_le_bytes());
    buf[OFFSET_CLASS] = class;
    buf[OFFSET_CLASS + 1..OFFSET_CLASS + 4].copy_from_slice(&[0, 0, 0]);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stamp {
    pub intended_ns: u64,
    pub actual_ns: u64,
    pub sequence: u64,
    /// Server's echo send instant. Zero upstream, and zero for a version-1 stamp
    /// — the egress leg simply produces no sample rather than one measured from
    /// the epoch.
    pub echo_actual_ns: u64,
    /// Server dwell (receive → send), a duration and therefore host-portable.
    /// Zero below version 3.
    pub hold_ns: u64,
    /// Datagram class. `CLASS_MOVE` below version 3.
    pub class: u8,
    /// The version this payload actually carried.
    pub version: u16,
}

/// Decode a stamp, or `None` when the datagram is not one of ours — a probe
/// frame, a short payload, a version we don't speak.
pub fn read_stamp(buf: &[u8]) -> Option<Stamp> {
    if buf.len() < STAMP_BYTES_V1 {
        return None;
    }
    let magic = u16::from_le_bytes([buf[0], buf[1]]);
    let version = u16::from_le_bytes([buf[2], buf[3]]);
    if magic != STAMP_MAGIC || !(version == 1 || version == 2 || version == 3) {
        return None;
    }
    if version >= 2 && buf.len() < STAMP_BYTES {
        return None;
    }
    if version == 3 && buf.len() < STAMP_BYTES_V3 {
        return None;
    }
    let read = |at: usize| {
        let mut octets = [0u8; 8];
        octets.copy_from_slice(&buf[at..at + 8]);
        u64::from_le_bytes(octets)
    };
    Some(Stamp {
        version,
        intended_ns: read(OFFSET_INTENDED),
        actual_ns: read(OFFSET_ACTUAL),
        sequence: read(OFFSET_SEQUENCE),
        echo_actual_ns: if version >= 2 {
            read(OFFSET_ECHO_ACTUAL)
        } else {
            0
        },
        hold_ns: if version == 3 { read(OFFSET_HOLD) } else { 0 },
        class: if version == 3 {
            buf[OFFSET_CLASS]
        } else {
            CLASS_MOVE
        },
    })
}

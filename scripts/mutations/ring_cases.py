"""Contained ring probes. The runner permits inversions only in the named test."""
GEOMETRY_FILE = "crates/native/src/stream_sink/geometry.rs"
RING = "crates/native/src/stream_sink/ring.rs"
PUSH = "crates/native/src/stream_sink/ring_push.rs"
NORMAL = "remainder >= rec_len + RECORD_HEADER_BYTES as u32"
PAD = "remainder >= rec_len"
GAP = "self.pending_gap_records > 0"
EMPTY = "self.pending_gap_records == 0"

TARGETS = {
    482: (GEOMETRY_FILE, None, "address == 0 || !address.is_multiple_of(8)"),
    483: (GEOMETRY_FILE, None, """!data_capacity.is_power_of_two()
            || !(MIN_DATA_CAPACITY..=MAX_DATA_CAPACITY).contains(&data_capacity)"""),
    484: (GEOMETRY_FILE, None, "len < DATA_OFFSET + data_capacity as usize"),
    485: (PUSH, f"if {NORMAL} {{\n            rec_len", NORMAL),
    486: (PUSH, f"else if {PAD} {{\n            remainder", PAD),
    487: (PUSH, f"if {NORMAL} {{\n            Some(rec_len)", NORMAL),
    488: (PUSH, f"else if {PAD} {{\n            Some(remainder)", PAD),
    489: (PUSH, None, "!payload.is_empty()"),
    490: (PUSH, None, "fill > self.high_water"),
    491: (PUSH, None, "payload.len() > max_payload_bytes(self.data_capacity)"),
    492: (PUSH, f"let gap_cost = if {GAP} {{", GAP),
    493: (PUSH, None, "self.fill() + gap_cost + record_cost > usable"),
    494: (PUSH, None, """self
            .config_u32(OFF_STATE)
            .compare_exchange(
                STATE_ACTIVE,
                STATE_TERMINAL_COMMITTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()"""),
    495: (PUSH, f"if {GAP} {{\n            let tail", GAP),
    496: (PUSH, None, "self.fill() + gap_cost + terminal_after <= self.data_capacity"),
    497: (PUSH, f"if {EMPTY} {{\n            self.pending_gap_start_offset", EMPTY),
    498: (PUSH, f"if {EMPTY} {{\n            return;", EMPTY),
}

LAYOUT = "stream_sink::tests::layout_validation_rejects_bad_geometry_before_touching_memory"
GEOMETRY = "stream_sink::tests::admission_and_placement_agree_with_the_last_header_boundary"
DATA = "stream_sink::tests::maximum_record_publishes_payload_and_peak_occupancy"
TERMINAL = "stream_sink::tests::full_ring_preserves_the_first_loss_and_queues_the_gap_before_eof"

RUST = {
    482: (LAYOUT, ["null and unaligned addresses must fail validation"]),
    483: (LAYOUT, ["the ring requires a bounded power-of-two capacity"]),
    484: (LAYOUT, ["one missing byte must reject the declared layout"]),
    485: (GEOMETRY, ["wrong admission cost for record 64"]),
    486: (GEOMETRY, ["wrong admission cost for record 72"]),
    487: (GEOMETRY, ["wrong placement for record 64"]),
    488: (GEOMETRY, ["wrong placement for record 72"]),
    489: (DATA, ["the first payload word must be copied"]),
    490: (DATA, ["the peak includes the header"]),
    491: (DATA, ["224 bytes must fit the payload cap", "E_SINK_OVERSIZED"]),
    492: (TERMINAL, ["without losses all 896 ordinary bytes must be usable"]),
    493: (DATA, ["an empty ring must admit a maximum-sized record"]),
    494: (TERMINAL, ["the first terminal must win"]),
    495: (TERMINAL, ["space remains for both gap and EOF"]),
    496: (TERMINAL, ["space remains for both gap and EOF"]),
    497: (TERMINAL, ["retain the first lost offset"]),
    498: (DATA, ["data alone must not emit a phantom gap"]),
}


def _before(file, anchor, guard):
    text = file.read_text()
    if text.count(anchor) != 1:
        raise ValueError(f"review ring probe safety barrier in {file}")
    file.write_text(text.replace(anchor, guard + anchor))


def prepare(work, ids):
    """Defense in depth for the disposable build. Barrier errors never count as kills.

    482–484 use validation alone, and 485–488 inspect costs and lengths
    without committing. The remaining probes use owned, initialized backing,
    one producer and fixed-offset observations, never a payload-derived read.
    """
    if not TARGETS.keys() & set(ids):
        return
    _before(work / RING, "        unsafe { std::ptr::write_bytes(base, 0, DATA_OFFSET) };", """
        assert!(!base.is_null() && (base as usize) % 8 == 0);
        assert!(data_capacity.is_power_of_two());
        assert!((MIN_DATA_CAPACITY..=MAX_DATA_CAPACITY).contains(&data_capacity));
        assert!(len >= DATA_OFFSET + data_capacity as usize);
""")
    _before(work / PUSH, "        let tail = self.tail();\n        let mut pos", """
        assert!(self.fill() as u64 + cost as u64 <= self.data_capacity as u64);
""")
    _before(work / PUSH, "        // SAFETY: pos + 32", """
        assert!(rec_len as usize >= RECORD_HEADER_BYTES + payload_len as usize);
        assert!(pos as u64 + rec_len as u64 <= self.data_capacity as u64);
""")

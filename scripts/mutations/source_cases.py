"""Mutate production Rust syntax consumed by source contracts, never their verdicts."""
from collections import defaultdict
from pathlib import Path

SRC = "crates/core/src/"
ADAPTER = "crates/native/src/"
GEOMETRY = "stream_sink::tests::layout_validation_is_numeric_and_precedes_all_memory_access"
SEND = "session_napi::tests::client_datagrams_stay_on_the_napi_runtime"
DROP = "spawn_tracked::tests::"
HOP = "client_runtime().spawn(async {}).await.unwrap(); "

# Source, unique insertion point, extra statement before that point.
TARGETS = {
    1501: (SRC + "stream_sink/geometry.rs", "if address == 0",
           "unsafe { (address as *mut u8).write_volatile(1); } "),
    1502: (SRC + "stream_sink/ring.rs", "Self::validate_layout(base.addr(), len, data_capacity)?;",
           "std::ptr::write_bytes(base, 0, DATA_OFFSET); "),
    1503: (SRC + "spawn_tracked.rs", "if let Some(f) = self.f.take()",
           'if self.f.is_none() { eprintln!("unexpected empty drop"); } '),
    1504: (ADAPTER + "client/session_ops.rs", "let (state, place, bytes) = match parked", HOP),
    1505: (ADAPTER + "client/session_ops.rs", "let (state, place, prepared) = match admitted", HOP),
}
RUST = {
    1501: (GEOMETRY, ["geometry must contain only numeric checks and success"]),
    1502: (GEOMETRY, ["init must validate before accessing memory"]),
    1503: (DROP + "drop_guard_only_calls_the_installed_callback", ["DropGuard must have no other drop effects"]),
    1504: (SEND, ["send_datagram_inner: body", "await client_runtime().spawn borrowed"]),
    1505: (SEND, ["send_datagram_batch_inner: body", "await client_runtime().spawn borrowed"]),
}


def prepare(work, ids):
    # Snapshot before other instrumentation. Mutated text is never compiled as
    # Rust, particularly the invalid memory accesses in 1501 and 1502.
    groups = defaultdict(list)
    for number in sorted(set(ids) & TARGETS.keys()):
        path, anchor, insertion = TARGETS[number]
        source = (work / path).read_text()
        if source.count(anchor) != 1:
            raise ValueError(f"{number}: ambiguous or missing source mutation in {path}")
        groups[path].append((number, source.replace(anchor, insertion + anchor)))
    for path, variants in groups.items():
        base = ADAPTER if path.startswith(ADAPTER) else SRC
        relative = Path(path).relative_to(base).as_posix()
        test = {"stream_sink": "stream_sink_tests.rs", "client": "session_napi_tests.rs",
                "spawn_tracked.rs": "spawn_tracked_tests.rs"}[relative.split("/")[0]]
        inspector = work / base / test
        text = inspector.read_text()
        anchor = f'include_str!("{relative}")'
        if text.count(anchor) != 1:
            raise ValueError(f"expected a single {anchor} in {test}")
        original = f"probe-{variants[0][0]}-original.txt"
        inspector.with_name(original).write_bytes((work / path).read_bytes())
        choice = f'include_str!("{original}")'
        for number, mutant in variants:
            name = f"probe-{number}-mutant.txt"
            inspector.with_name(name).write_text(mutant)
            choice = (f'if crate::mutation_probe({number}, false) {{ include_str!("{name}") }} '
                      f'else {{ {choice} }}')
        inspector.write_text(text.replace(anchor, choice))

"""Linux GNU native lib only. Never count an unsupported N-API/OS call as coverage."""
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

FOCUSED = [
    "arm64_allocator::tests::miri_checks::miri_zeroed_receive_layout",
    "arm64_allocator::tests::miri_checks::miri_resize_across_both_routes",
    "rate_limit::tests::miri_table_crosses_capacity",
]


# Changes to the native timing inventory require explicit review, even when
# the replacement list happens to contain the same number of unique names.
INVENTORY_SHA256 = "bedd1c6a39d9182baefd1da7291082ebd76830fe171c5cf2f18112dd47ccbfcc"
SHARED = {
    "client_stream::write_admit_tests::a_write_timing_out_at_the_gate_counts_a_wait_and_a_timeout",
    "session_registry::tests::parked_datagram_sends_hold_at_most_the_session_budget_and_release_it",
}


def pairs():
    lines = Path(__file__).with_name("miri-deadlines.txt").read_text().splitlines()
    digest = hashlib.sha256(("\n".join(lines) + "\n").encode()).hexdigest()
    if digest != INVENTORY_SHA256 or len(set(lines)) != 21 or not SHARED.issubset(lines):
        raise ValueError("unexpected native timing inventory")
    mapped = [(name, name if name in SHARED else name + "_safety") for name in lines]
    if len({safety for _, safety in mapped}) != len(lines):
        raise ValueError("duplicate interpreter case")
    return mapped


def cases(lane):
    if lane == "focused":
        return [(name, "miri", 2400) for name in FOCUSED]
    index = ["deadlines-0", "deadlines-1", "deadlines-2"].index(lane)
    return [case for native, safety in pairs()[index::3]
            for case in [(native, "native", 480), (safety, "miri", 600)]]


def classify(name, code, log):
    if "undefined behavior" in log.lower():
        return "UB"
    if code == 124:
        return "timeout"
    if "unsupported operation" in log or "unsupported foreign" in log:
        return "unsupported"
    if "panicked at" in log:
        return "panic"
    if code:
        return "error"
    if (f"test {name} ... ok" not in log.splitlines()
            or "test result: ok. 1 passed; 0 failed; 0 ignored;" not in log):
        return "missing-evidence"
    return "pass"


def run(out, name, mode, limit):
    cmd = ["cargo"] + (["miri"] if mode == "miri" else ["+1.100.1"])
    cmd += ["test", "--locked", "-p", "native", "--lib", "--", "--exact", name]
    # Keep isolation, leak detection and the original native timing assertions.
    flags = ""
    start = time.monotonic()
    path = out / (mode + "-" + name.replace("::", ".") + ".log")
    with path.open("wb") as stream:
        proc = subprocess.Popen(cmd, start_new_session=True, stdout=stream,
                                stderr=subprocess.STDOUT, env=dict(os.environ, MIRIFLAGS=flags))
        try:
            code = proc.wait(timeout=limit)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait(timeout=10)
            code = 124
    result = classify(name, code, path.read_text(errors="replace"))
    return dict(test=name, mode=mode, limit=limit, seconds=round(time.monotonic()-start, 2),
                code=code, flags=flags, result=result, log=path.name)


def main(lane):
    out = Path(".release-evidence/miri") / lane
    out.mkdir(parents=True, exist_ok=False)
    plan = cases(lane)
    mapping = []
    if lane != "focused":
        mapping = [
            {"native": a[0], "miri": b[0]}
            for a, b in zip(plan[::2], plan[1::2], strict=True)
        ]
    manifest = dict(sha=os.getenv("GITHUB_SHA"), cases=plan, pairs=mapping)
    (out / "plan.json").write_text(json.dumps(manifest, indent=2) + "\n")
    results = []
    with (out / "results.jsonl").open("w") as report:
        for case in plan:
            row = run(out, *case)
            print(json.dumps(row), file=report, flush=True)
            print(row, flush=True)
            results.append(row["result"])
    # Every listed case must pass independently in its assigned runtime.
    return int(results != ["pass"] * len(plan))


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))

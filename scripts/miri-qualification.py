"""Linux GNU native lib only. Never count an unsupported N-API/OS call as coverage."""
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


def cases(lane):
    if lane == "focused":
        return [(name, "miri", 2400) for name in FOCUSED]
    deadlines = Path(__file__).with_name("miri-deadlines.txt").read_text().splitlines()
    if len(deadlines) != 21 or len(set(deadlines)) != 21 or not all(deadlines):
        raise ValueError("expected 21 unique deadline controls")
    index = ["deadlines-0", "deadlines-1", "deadlines-2"].index(lane)
    return [(name, mode, limit) for name in deadlines[index::3]
            for mode, limit in [("native", 480), ("miri", 600)]]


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
    # Miri isolation uses its deterministic virtual clock. Native controls
    # retain the real clock and the same test-level deadlines.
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
    (out / "plan.json").write_text(json.dumps(dict(sha=os.getenv("GITHUB_SHA"), cases=plan)))
    results = []
    with (out / "results.jsonl").open("w") as report:
        for case in plan:
            row = run(out, *case)
            print(json.dumps(row), file=report, flush=True)
            print(row, flush=True)
            results.append(row["result"])
    # Native passes provide diagnostic context only. A panic under Miri
    # still requires investigation, even in a historically slow test.
    return int(results != ["pass"] * len(plan))


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))

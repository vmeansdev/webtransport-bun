"""Reproduce the 4.38 four-arm experiment on a fresh macOS addon."""
import hashlib
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import time

revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
assert revision == os.environ["GITHUB_SHA"]
out = Path(".release-evidence/parked") / revision
out.mkdir(parents=True, exist_ok=False)
addon, = Path("crates/native").glob("webtransport-native.*.node")
assert not Path("packages/webtransport/prebuilds").exists()
print(revision, addon, hashlib.sha256(addon.read_bytes()).hexdigest(), flush=True)
arms = [0, 4, 16, 64]
results = {k: [] for k in arms}
for r in range(6):
    for i in range(4):
        k = arms[(i+r) % 4]
        for attempt in range(30):
            if subprocess.run(["bash", "scripts/check-load.sh"]).returncode == 0:
                break
            time.sleep(10)
        else:
            raise RuntimeError("host never became quiet")
        env = dict(os.environ, WEBTRANSPORT_NATIVE_ADDON_PATH=str(addon.resolve()),
                   WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN="1",
                   PARK_SESSIONS="16", PARK_SENDS_PER_SESSION=str(k),
                   RR_ROUNDS="5000", BULK_BYTES="16777216")
        path = out / f"{r}-{k}.log"
        with path.open("w") as log:
            subprocess.run(["bun", "tools/bench/parked-sends.ts"], env=env,
                           stdout=log, stderr=subprocess.STDOUT, timeout=240, check=True)
        row, = [json.loads(line) for line in path.read_text().splitlines() if line.startswith("{")]
        assert row["parkedExpected"] == row["backpressureWaitBefore"] == 16*k
        assert row["settledEarly"] == row["backpressureTimeouts"] == 0
        print(r, k, row, flush=True)
        if r:
            results[k].append(row)
failures = []
for metric in ("rr_us", "bulk_mibps"):
    samples = [[row[metric] for row in results[k]] for k in arms]
    assert all(len(v) == 5 and all(math.isfinite(x) and x > 0 for x in v) for v in samples)
    means = list(map(statistics.mean, samples))
    # Student t, 4 degrees of freedom, two-sided 95% confidence.
    half = 2.7764451051977987 * statistics.stdev(samples[0]) / math.sqrt(5)
    print(metric, means, "baseline half width", half)
    for k, mean in zip(arms[1:], means[1:]):
        if abs(mean - means[0]) > half:
            failures.append((metric, 16*k, mean))
if failures:
    raise RuntimeError(f"outside baseline interval: {failures}")

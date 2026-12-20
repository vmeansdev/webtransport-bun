"""One child per historical routing regression, after the protected baseline."""
import json
import os
import subprocess
import tempfile
from pathlib import Path

helpers = Path("packages/webtransport/test/helpers").resolve()
child = str(helpers / "promise-teardown-child.ts")
node = ["node", "--experimental-transform-types", "--no-warnings", "--import",
        (helpers / "node-ts-register.mjs").as_uri()]
sides = {
    "streams": {"bidi/feed_read_group": "bidi.feedReadGroup",
                "uni_recv/feed_read_group": "uniRecv.feedReadGroup",
                "uni_recv/read_batch": "uniRecv.readBatch",
                "bidi/sink_wait_exit": "bidi.sinkWaitExit",
                "uni_recv/sink_wait_exit": "uniRecv.sinkWaitExit"},
    "client-streams": {"open/bidi": "createBidiStream", "open/uni": "createUniStream"},
    "tls": {"tls": "replaceSniCerts"},
}


def run(args, **env):
    return subprocess.run(args, timeout=40, text=True, errors="replace",
                          capture_output=True, env={**os.environ, **env})


def require(ok, result):
    if not ok:
        raise RuntimeError((result.args, result.returncode, result.stdout[-2000:],
                            result.stderr[-2000:]))


for side, methods in sides.items():
    for runtime in [node, ["bun"]]:
        args = [*runtime, child, side]
        for target in ["", *methods]:
            # Worker and child can interleave writes to stderr. Read a dedicated
            # per-run file published synchronously before worker termination.
            with tempfile.TemporaryDirectory() as tmp:
                receipt = Path(tmp) / "ready.json"
                result = run(args, WT_CONTROL=f"control/{target}", WT_READY_FILE=str(receipt))
                require(receipt.is_file(), result)
                ready = json.loads(receipt.read_text())
            log = result.stderr.splitlines()
            require(ready is not None, result)
            for key, name in methods.items():
                require(name in ready["pending"], result)
                if side != "streams":
                    require(ready["depth"][name] >= 100, result)
                protected = f"PROTECTED control/{key}" in log
                bypass = f"BYPASS control/{key}" in log
                require(protected == (key != target) and bypass == (key == target), result)
            # Bun can survive the historical route. Reject that route from
            # positive evidence even if it did not cause an observable abort.
            if result.returncode == 0:
                require('__RESULT__{"survived":true' in result.stdout, result)
                require("panicked" not in result.stderr, result)
            else:
                require(target and result.returncode in (-6, 134), result)
            print(runtime[0], side, target or "protected", result.returncode, flush=True)

reader = run(["bun", "scripts/lifecycle-controls/reader.ts"], WT_PARK="1")
require(reader.returncode == 0 and "ABORTED_BRIDGES 1" in reader.stderr.splitlines()
        and "reader observed E_SESSION_CLOSED" in reader.stdout, reader)
print(reader.stdout)

"""Run activated branch inversions against exact Rust and Bun tests."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import unittest
import sys
import tempfile

from build import ROOT, compile_target, environment, instrument, run, snapshot
from rust_tests import rust_test_kind
from targets import ADDON, RUST, TARGETS, CONTAINED
from aggregate import supported_ids, REQUIRED
import harness
import source_cases

PHASES = ("original", "inverted", "restored")


def addon_report(text, name):
    """Use one exact Bun result and its emitted failure, never source, title or stack."""
    results = list(re.finditer(r"^\((pass|fail)\) (.+)$", text, re.M))
    if len(results) != 1:
        return None
    result = results[0]
    label = re.sub(r" \[[\d.]+(?:ms|s)\]$", "", result[2])
    if label != name and not label.endswith(" > " + name):
        return None
    counts = re.findall(r"^ (\d+) (pass|fail)$", text, re.M)
    passed = result[1] == "pass" and counts == [("1", "pass"), ("0", "fail")]
    failed = result[1] == "fail" and counts == [("0", "pass"), ("1", "fail")]
    # A nested Bun process can include its own frame in the outer error.
    # Require all fragments in the same final emitted diagnostic block. Bun
    # heads an uncaught error that has a `code` with that code.
    block = []
    active = False
    for line in text[:result.start()].splitlines():
        if re.match(r"^(?:error|\w*Error|E_[A-Z_]+):", line):
            block = [line]
            active = True
        elif re.match(r"^\s*\d+ \|", line):
            block = []
            active = False
        elif re.match(r"^\s+at ", line):
            active = False
        elif active:
            block.append(line)
    return passed, failed, "\n".join(block)


def evaluate(code, text, trace, number, name, inverted, fragments, diagnostics=""):
    # Rust libtest writes its report to stdout. Concurrent tasks may emit
    # diagnostics between any two writes, even in the middle of the summary.
    evidence = text + "\n" + diagnostics
    if code is None or re.search(r"this test timed out after|test timed out after", evidence):
        return "timeout"
    if code < 0 or "panic in a destructor during cleanup" in evidence:
        return "abort"
    expected = {f"{number} {str(inverted).lower()} {v}" for v in ("false", "true")}
    observed = set(trace.splitlines())
    if not observed or observed - expected or (number == 678 and observed != expected):
        return "activation-missing"
    addon = number in ADDON
    if addon:
        report = addon_report(text, name)
        if report is None:
            return "test-missing"
        passed, failed, evidence = report
        found = True
    else:
        lines = text.splitlines()
        results = [line for line in lines if line.startswith("test result:")]
        tests = [line for line in lines if line.startswith(f"test {name} ... ")]
        # 252 re-execs the exact test in enabled and disabled children.
        # Its inverted enabled child fails first, so disabled is never launched.
        count = (2 if inverted and code == 101 else 3) if number == 252 else 1
        found = len(tests) == count
        passed = (tests == [f"test {name} ... ok"] * count and len(results) == count
                  and all(line.startswith("test result: ok. 1 passed; 0 failed;") for line in results))
        failed = (tests == [f"test {name} ... FAILED"] * count and len(results) == count
                  and all(line.startswith("test result: FAILED. 0 passed; 1 failed;") for line in results))
    if not found:
        return "test-missing"
    if code == 0 and passed:
        return "pass"
    if not inverted or not failed or code != (1 if addon else 101):
        return "unexpected-exit"
    if not fragments or not all(fragment in evidence for fragment in fragments):
        return "wrong-failure"
    return "detected"


def disposition(number, results):
    if results[0] != "pass" or results[2] != "pass":
        return "invalid-control"
    if number == 678:
        return "equivalent" if results[1] == "pass" else "unexpected-change"
    return {"detected": "killed", "pass": "survived"}.get(results[1], results[1])


def needs_both_engines(suite):
    # The native relay uses a certificate created by the WASM fixture.
    # Read-beside-write also exercises the WASM peer when available.
    return "/cross-engine/" in suite or suite.endswith((
        "/foreign-session-end-relay.test.ts",
        "/read-beside-write-at-session-end.test.ts",
    ))


from split_shards import SPLITS

# Rust guide compliance probes. A hosted native harness probe takes about 50
# seconds, so six per job keep each under the ten-minute job limit.
# The second wave (5710 on) continues the native numbering after shard 12 and
# splits its WASM probes over two jobs. Its review fixes (5799-5803) add four
# native probes, filling rust-guide-24 and opening rust-guide-25; 5800 is an
# addon probe and runs in core. 5804, a reference probe from the phase 6
# review, joins rust-guide-ref-b. The phase 8 audit fixes add five native
# probes (5843-5847), which fill rust-guide-25, and six reference probes
# (5848-5853) in rust-guide-ref-c; the WASM probe 5854 fills rust-guide-wasm-c.
# The phase 8 maintainer decisions on the native client add seven native
# probes: 5855-5860 fill rust-guide-26 and 5861 opens rust-guide-27. Those on
# native streams add five native probes (5862-5866), which fill rust-guide-27,
# and the addon probe 5867, which runs in core. Those on native core and IO
# add ten native probes: 5868-5873 fill rust-guide-28 and 5874-5877 open
# rust-guide-29. The WASM decisions add four probes (5878-5881), which open
# rust-guide-wasm-d. The g6-server session-task decision adds six reference
# probes (5882-5887), which open rust-guide-ref-d. The review of those
# decisions adds native probes 5888 and 5889, which fill rust-guide-29, and
# 5890, which joins rust-guide-12; the WASM probe 5891 in rust-guide-wasm-d;
# reference probes 5892 and 5893, which open rust-guide-ref-e; and the addon
# probe 5894, which runs in core. The server environment-teardown decision
# adds six native probes (5895-5900), which open rust-guide-30. Its review
# fixes add eight native probes: 5901-5906 open rust-guide-31 and 5907-5908
# open rust-guide-32; the addon probe 5909 runs in core. The review of close's
# promise adds the native probe 5910, which joins rust-guide-32, and addon
# probes 5911-5912, which run in core; 5897 moves to the drain's end. The
# session promise conversion adds addon probes 5913-5916, which run in core;
# the handle promise conversion adds addon probes 5917-5921, also in core;
# the stream handle conversion adds addon probes 5922-5928, also in core, and
# the gate against napi-rs promises adds 5929-5933 to rust-lint-policy. The
# review of that conversion adds the stream-open addon probes 5934-5935, in
# core, and gate probes 5936-5938, in rust-lint-policy. The fix for the
# parked-send wake cost (exception 4.38) adds native probes 5939-5944, which
# open rust-guide-33. The bounded socket release adds native probes 5958-5963,
# which open rust-guide-34. The CI review fixes add native probes 5964-5972:
# the connect order and the deterministic wait siblings (5964-5969) open
# rust-guide-35, the endpoint linger (5970-5972) opens rust-guide-36. The
# early end of the draining state adds quinn-proto probes 5973-5978, which
# open rust-guide-37. The grouped-datagram scenario adds load client probes
# 5979-5981, which join rust-guide-ref-e, and harness probes 5982-5986, which
# run in residency.
def guide_suite(first, last, suite):
    return sorted(n for n, case in harness.CASES.items() if first <= n <= last and case[3] == suite)


GUIDE_NATIVE = guide_suite(5617, 5709, "native")
GUIDE_NATIVE_B = guide_suite(5710, 5804, "native")
GUIDE_WASM_B = guide_suite(5710, 5804, "wasm")


def guide_shard(number):
    suite = harness.CASES[number][3]
    if number >= 5710:
        if suite == "native":
            return f"rust-guide-{13 + GUIDE_NATIVE_B.index(number) // 6}"
        if suite == "wasm":
            return ("rust-guide-wasm-b", "rust-guide-wasm-c")[GUIDE_WASM_B.index(number) // 8]
        return "rust-guide-ref-b"
    if suite == "native":
        return f"rust-guide-{GUIDE_NATIVE.index(number) // 6}"
    return "rust-guide-wasm" if suite == "wasm" else "rust-guide-ref"


def selection_shard(number):
    return kind(number) if number in harness.CASES or 5565 <= number <= 5596 else "core"


def kind(number):
    if 5565 <= number <= 5596:
        return "rust-pool"
    # Share native rebuilds with the shorter owner shard.
    if number in (3405, 5564):
        return "rust-owner-d"
    if 5597 <= number <= 5607 or 5612 <= number <= 5616 or 5952 <= number <= 5957:
        return "rust-load-open"
    if 5617 <= number <= 5804 and number in harness.CASES:
        return guide_shard(number)
    if 5805 <= number <= 5842 or 5929 <= number <= 5933 or 5936 <= number <= 5938:
        return "rust-lint-policy"
    if 5843 <= number <= 5853:
        return "rust-guide-25" if harness.CASES[number][3] == "native" else "rust-guide-ref-c"
    if number == 5854:
        return "rust-guide-wasm-c"
    if 5855 <= number <= 5866:
        return "rust-guide-26" if number <= 5860 else "rust-guide-27"
    if 5868 <= number <= 5877:
        return "rust-guide-28" if number <= 5873 else "rust-guide-29"
    if 5878 <= number <= 5881:
        return "rust-guide-wasm-d"
    if 5882 <= number <= 5887:
        return "rust-guide-ref-d"
    if number in (5888, 5889):
        return "rust-guide-29"
    if number == 5890:
        return "rust-guide-12"
    if number == 5891:
        return "rust-guide-wasm-d"
    if number in (5892, 5893):
        return "rust-guide-ref-e"
    if 5895 <= number <= 5900:
        return "rust-guide-30"
    if 5901 <= number <= 5910 and number != 5909:
        return "rust-guide-31" if number <= 5906 else "rust-guide-32"
    if 5939 <= number <= 5944:
        return "rust-guide-33"
    if 5958 <= number <= 5963:
        return "rust-guide-34"
    if 5964 <= number <= 5972:
        return "rust-guide-35" if number <= 5969 else "rust-guide-36"
    if 5973 <= number <= 5978:
        return "rust-guide-37"
    if 5979 <= number <= 5986:
        return "rust-guide-ref-e" if number <= 5981 else "residency"
    if 5557 <= number <= 5563 or 5608 <= number <= 5611:
        return "repo-policy"
    for shard, ids in SPLITS.items():
        if number in ids:
            return shard
    if number in harness.CASES:
        suite = harness.CASES[number][3]
        if suite in ('native',) and 5190 <= number <= 5193:
            return "rust-carry"
        if suite in ('native',) and 5152 <= number <= 5155:
            return "rust-nanos"
        if suite in ('native',) and 4930 <= number <= 4935:
            return "rust-ticket-wake"
        if suite in ('native',) and 4773 <= number <= 4777:
            return "rust-tickets"
        if suite in ('native',) and 4760 <= number <= 4767:
            return "rust-line"
        if suite in ('load-client',) and (4800 <= number <= 4808 or 4986 <= number <= 4989):
            return "rust-totals"
        if suite in ('quinn-proto',) and (4508 <= number <= 4509 or 4916 <= number <= 4918 or 5030 <= number <= 5035):
            return "rust-ack-6"
        if suite == 'quinn-proto' and number in (5360, 5361):
            return 'rust-ack-0'
        if suite == 'quinn-proto' and number in (5362, 5363):
            return 'rust-ack-1'
        if suite in ('quinn-proto',) and 4500 <= number <= 4507:
            return "rust-ack-5"
        if suite in ('quinn-proto',) and 4492 <= number <= 4499:
            return "rust-ack-4"
        if suite in ('quinn-proto',) and 4484 <= number <= 4491:
            return "rust-ack-3"
        if suite in ('quinn-proto',) and 4476 <= number <= 4483:
            return "rust-ack-2"
        if suite in ('quinn-proto',) and 4468 <= number <= 4475:
            return "rust-ack-1"
        if suite in ('quinn-proto',) and 4460 <= number <= 4467:
            return "rust-ack-0"
        if suite in ('native',) and 4400 <= number <= 4407:
            return "rust-snapshot"
        if suite in ('quinn-proto',) and 4316 <= number <= 4319:
            return "rust-peer-7"
        if suite in ('quinn-proto',) and 4308 <= number <= 4315:
            return "rust-peer-6"
        if suite in ('quinn-proto',) and (4300 <= number <= 4307 or number == 5036):
            return "rust-peer-5"
        if suite in ('quinn-proto',) and 4292 <= number <= 4299:
            return "rust-peer-4"
        if suite in ('quinn-proto',) and 4284 <= number <= 4291:
            return "rust-peer-3"
        if suite in ('quinn-proto',) and (4276 <= number <= 4283 or 5100 <= number <= 5102):
            return "rust-peer-2"
        if suite in ('quinn-proto',) and 4268 <= number <= 4275:
            return "rust-peer-1"
        if suite in ('quinn-proto',) and 4260 <= number <= 4267:
            return "rust-peer-0"
        if suite in ('native',) and 4184 <= number <= 4197:
            return "rust-successor"
        if suite in ('quinn-proto',) and 4180 <= number <= 4183:
            return "rust-pn"
        if suite in ('wtransport-qpack',) and 4155 <= number <= 4158:
            return "rust-qpack-wire"
        if suite in ('wtransport-qpack', 'wtransport-refuse') and 4148 <= number <= 4154:
            return "rust-qpack"
        if suite in ('quinn-proto',) and 4140 <= number <= 4147:
            return "rust-ack-cache"
        if suite in ('quinn-proto',) and 4132 <= number <= 4139:
            return "rust-packet-4"
        if suite in ('quinn-proto',) and 4124 <= number <= 4131:
            return "rust-packet-3"
        if suite in ('quinn-proto',) and 4116 <= number <= 4123:
            return "rust-packet-2"
        if suite in ('quinn-proto',) and 4108 <= number <= 4115:
            return "rust-packet-1"
        if suite in ('quinn-proto',) and 4100 <= number <= 4107:
            return "rust-packet-0"
        if suite == "load-client" and (4080 <= number <= 4083 or 4362 <= number <= 4364):
            return "rust-load-open"
        if suite == "quinn-proto" and 4060 <= number <= 4063:
            return "rust-token-log"
        if suite == "wtransport-proto" and 4040 <= number <= 4046:
            return "rust-bytes"
        if suite == "quinn-proto" and (3840 <= number <= 3845 or 4050 <= number <= 4051):
            return "rust-layout"
        if suite == "wtransport-lib" and (3780 <= number <= 3785 or 4052 <= number <= 4053):
            return "rust-goaway"
        if suite == "wtransport-drain" and 3753 <= number <= 3758:
            return "rust-drain"
        if suite == "wtransport-lib" and 3746 <= number <= 3752:
            return "rust-mailbox"
        if suite == "wtransport-lib" and 3740 <= number <= 3745:
            return "rust-handoff"
        if suite == "native" and 3720 <= number <= 3724:
            return "rust-ancillary"
        if suite == "quinn-proto" and 3681 <= number <= 3688:
            return "rust-quinn-data"
        if suite == "native" and 3670 <= number <= 3677:
            return "rust-ingress"
        if suite == "native" and (3640 <= number <= 3646 or 4054 <= number <= 4055):
            return "rust-sink"
        if suite == "wasm" and (3630 <= number <= 3634 or 4070 <= number <= 4071):
            return "rust-tunnel"
        if suite == "native" and 3600 <= number <= 3604:
            return "rust-reexec"
        if suite == "quinn-proto" and (3590 <= number <= 3597 or number == 5500):
            return "rust-handles"
        if suite == "early-data":
            return "rust-early"
        if suite == "load-client" and (3502 <= number <= 3506 or 4030 <= number <= 4033):
            return "rust-load"
        if suite == "wtransport-proto":
            return "rust-frames"
        if suite == "native" and 3440 <= number <= 3444:
            return "rust-pacer"
        if suite == "native" and (3370 <= number <= 3374 or number == 3400):
            return "rust-batch"
        if suite == "native" and number in (3401, 3402):
            return "rust-owner-a"
        if suite == "native" and 3330 <= number <= 3336:
            return "rust-route"
        if suite == "native" and (2874 <= number <= 2875 or 3310 <= number <= 3312 or 3403 <= number <= 3404):
            return "rust-lifecycle"
        if suite == "native" and (2871 <= number <= 2873 or 3172 <= number <= 3175):
            return "rust-discard"
        if suite == "native" and (3130 <= number <= 3131 or 3167 <= number <= 3171):
            return "rust-session"
        if suite == "native" and (2637 <= number <= 2640 or 2811 <= number <= 2813 or 3196 <= number <= 3198):
            return "rust-wait"
        if suite == "quinn-proto" and 3001 <= number <= 3016:
            return "rust-mtu-a" if number <= 3008 else "rust-mtu-b"
        if suite == "quinn-proto" and 2743 <= number <= 2749:
            return "rust-close"
        if suite == "quinn-proto" and 2724 <= number <= 2742:
            return "rust-order" if number <= 2733 else "rust-overlap"
        if suite == "quinn-proto" and 2713 <= number <= 2723:
            return "rust-fork"
        if suite == "quinn-proto":
            return "rust-quinn"
        if suite == "wasm" and 2451 <= number <= 2485:
            return f"rust-codec-{1 + (number - 2451) // 7}"
        if suite == "wasm":
            return "rust-wasm"
        if suite == "native" and (2266 <= number <= 2270 or 2279 <= number <= 2280 or 2631 <= number <= 2632):
            return "rust-wire"
        if suite == "native" and 2271 <= number <= 2278:
            return "rust-child"
        if suite == "native" and (2261 <= number <= 2265 or 2634 <= number <= 2636):
            return "rust-bridge"
        if suite == "native" and 2251 <= number <= 2258:
            return "rust-budget"
        if suite == "native" and 1977 <= number <= 1984:
            return "rust-tls"
        if suite == "native" and 5545 <= number <= 5556:
            return ("rust-owner-a", "rust-owner-b", "rust-owner-c", "rust-owner-d")[(number - 5545) // 3]
        if suite == "native" and 5501 <= number <= 5504:
            return "rust-cadence-a"
        if suite == "native" and 5505 <= number <= 5507:
            return "rust-cadence-b"
        if suite == "native" and 1949 <= number <= 1952:
            return "rust-writes-a"
        if suite == "native" and (number == 1953 or 2281 <= number <= 2283):
            return "rust-writes-b"
        if suite == "native" and number >= 1901:
            return "rust-admission"
        if suite == "native":
            return "rust-fixtures"
        if 5523 <= number <= 5544:
            return "neighbors"
        if 5508 <= number <= 5522:
            return "upload"
        if 5450 <= number <= 5458:
            return "upload"
        if 5400 <= number <= 5409:
            return "upload"
        if 5410 <= number <= 5416:
            return "residency"
        if 5370 <= number <= 5377:
            return "upload"
        if 5290 <= number <= 5299:
            return "upload"
        if 5350 <= number <= 5352:
            return "residency"
        if 4630 <= number <= 4676 or 4708 <= number <= 4731 or 4850 <= number <= 4869 or 4900 <= number <= 4909 or 5020 <= number <= 5029 or 5220 <= number <= 5279:
            return "residency"
        if "/wasm/" in suite or needs_both_engines(suite):
            return "engine-pairs" if number >= 2801 else "wasm-fixtures"
        if 3820 <= number <= 3834 or 3930 <= number <= 3949 or 5050 <= number <= 5062 or 5070 <= number <= 5071 or 5150 <= number <= 5151 or 5080 <= number <= 5097 or number in (5160, 5161, 5171, 5185):
            return "upload"
        if (3870 <= number <= 3929 or 3950 <= number <= 4009
                or 4320 <= number <= 4346 or 4560 <= number <= 4602 or 4960 <= number <= 4985 or 4990 <= number <= 5002 or 5040 <= number <= 5042):
            return "repo-policy"
        if 2160 <= number <= 2179 or number >= 2551:
            return "evidence"
        return "harness"
    if number in ADDON:
        return "addon"
    return "wasm" if TARGETS[number][0].startswith("crates/wasm/") else "native"


def probe(number, binary, work, output, revision):
    env = environment()
    if number in ADDON:
        file, name, fragments = ADDON[number]
        selector = re.escape(name).replace(r"\ ", " ") + "$"
        command = ["bun", "test", "./packages/webtransport/test/" + file, "-t", selector]
        env["WEBTRANSPORT_NATIVE_ADDON_PATH"] = str(binary)
    else:
        name, fragments = RUST[number]
        command = [binary, name, "--exact", "--nocapture"]
    results = []
    for phase in PHASES:
        inverted = phase == "inverted"
        log = output / f"{number}-{phase}.log"
        trace = log.with_suffix(".trace")
        env.update(WT_PROBE_ID=str(number), WT_PROBE_INVERT=str(int(inverted)),
                   WT_PROBE_TRACE=str(trace))
        errors = None if number in ADDON else log.with_suffix(".stderr.log")
        code = run(command, work, env, log, 45, diagnostics=errors)
        results.append(evaluate(code, log.read_text(errors="replace"),
                                trace.read_text() if trace.exists() else "",
                                number, name, inverted, fragments,
                                errors.read_text(errors="replace") if errors else ""))
    return dict(revision=revision, host=sys.platform, id=number, structural=number in source_cases.TARGETS, contained=number in CONTAINED, test=name, target=TARGETS[number][0],
                phases=dict(zip(PHASES, results)), disposition=disposition(number, results))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="new directory for logs and results")
    parser.add_argument("ids", type=int, nargs="*")
    parser.add_argument("--shard", choices=["core", "harness", "harness-b", "neighbors", "evidence", "evidence-b", "upload", "residency", "repo-policy", "wasm-fixtures", "engine-pairs", "engine-pairs-b", "rust-fixtures", "rust-wasm", "rust-wasm-b", "rust-admission", "rust-tls", "rust-tls-b", "rust-budget", "rust-writes-a", "rust-writes-b", "rust-cadence-a", "rust-cadence-b", "rust-owner-a", "rust-owner-b", "rust-owner-c", "rust-owner-d", "rust-pool", "rust-mtu-a", "rust-mtu-b", "rust-discard", "rust-lifecycle", "rust-route", "rust-batch", "rust-load", "rust-early", "rust-handles", "rust-reexec", "rust-tunnel", "rust-sink", "rust-ingress", "rust-quinn-data", "rust-ancillary", "rust-handoff", "rust-mailbox", "rust-drain", "rust-goaway", "rust-layout", "rust-bytes", "rust-token-log", "rust-load-open", "rust-packet-0", "rust-packet-1", "rust-packet-2", "rust-packet-3", "rust-packet-4", "rust-ack-cache", "rust-qpack", "rust-qpack-wire", "rust-pn", "rust-successor", "rust-peer-0", "rust-peer-1", "rust-peer-2", "rust-peer-3", "rust-peer-4", "rust-peer-5", "rust-peer-6", "rust-peer-7", "rust-snapshot", "rust-snapshot-b", "rust-ack-0", "rust-ack-1", "rust-ack-2", "rust-ack-3", "rust-ack-4", "rust-ack-5", "rust-ack-6", "rust-totals", "rust-line", "rust-line-b", "rust-tickets", "rust-ticket-wake", "rust-nanos", "rust-carry", "rust-frames", "rust-pacer", "rust-session", "rust-bridge", "rust-child", "rust-wire", "rust-wire-b", "rust-close", "rust-order", "rust-overlap", "rust-wait", "rust-wait-b", "rust-fork", "rust-quinn", "rust-codec-1", "rust-codec-2", "rust-codec-3", "rust-codec-4", "rust-codec-5", "rust-guide-0", "rust-guide-1", "rust-guide-2", "rust-guide-3", "rust-guide-4", "rust-guide-5", "rust-guide-6", "rust-guide-7", "rust-guide-8", "rust-guide-9", "rust-guide-10", "rust-guide-11", "rust-guide-12", "rust-guide-wasm", "rust-guide-ref", "rust-guide-13", "rust-guide-14", "rust-guide-15", "rust-guide-16", "rust-guide-17", "rust-guide-18", "rust-guide-19", "rust-guide-20", "rust-guide-21", "rust-guide-22", "rust-guide-23", "rust-guide-24", "rust-guide-25", "rust-guide-26", "rust-guide-27", "rust-guide-28", "rust-guide-29", "rust-guide-30", "rust-guide-31", "rust-guide-32", "rust-guide-33", "rust-guide-34", "rust-guide-35", "rust-guide-36", "rust-guide-37", "rust-guide-wasm-b", "rust-guide-wasm-c", "rust-guide-wasm-d", "rust-guide-ref-b", "rust-guide-ref-c", "rust-guide-ref-d", "rust-guide-ref-e", "rust-lint-policy", "rust-native-1", "rust-native-2", "rust-native-3", "rust-native-4"])
    args = parser.parse_args()
    supported = supported_ids(sys.platform)
    ids = args.ids or sorted(supported)
    if args.shard:
        if args.ids:
            parser.error("choose either shard or ids")
        ids = [i for i in ids if selection_shard(i) == args.shard]
        if not ids:
            parser.error("empty shard")
    unavailable = set(TARGETS) - supported
    if unavailable:
        print(f"Requires another host: {sorted(unavailable)}", flush=True)
    if unavailable.intersection(ids):
        parser.error("requested mutation is unavailable on this host")
    if set(TARGETS) != REQUIRED:
        parser.error("target manifest differs from required inventory")
    if set(TARGETS) != RUST.keys() | ADDON.keys() or RUST.keys() & ADDON.keys():
        parser.error("manifest mismatch")
    if len(set(ids)) != len(ids) or set(ids) - TARGETS.keys():
        parser.error("duplicate or unknown mutation ID")
    from checks import RunnerChecks
    from aggregate_checks import AggregateChecks
    tests = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(case)
                               for case in (RunnerChecks, AggregateChecks))
    if not unittest.TextTestRunner().run(tests).wasSuccessful():
        return 1
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    if subprocess.run(["git", "diff", "--quiet", "HEAD", "--"], cwd=ROOT).returncode:
        parser.error("commit tracked changes first. The runner tests HEAD")
    env = environment()
    if args.output:
        output = args.output.resolve()
        output.mkdir(parents=True, exist_ok=False)
    else:
        directory = ROOT / ".release-evidence"
        directory.mkdir(exist_ok=True)
        output = Path(tempfile.mkdtemp(prefix=f"mutations-{revision[:12]}-", dir=directory))
    print(f"Testing {revision} with evidence in {output}", flush=True)
    failed = False
    with tempfile.TemporaryDirectory(prefix="wt-probes-") as tmp:
        with (output / "results.jsonl").open("x") as ledger:
            for group in ("native", "wasm", "addon", "harness", "harness-b", "neighbors", "evidence", "evidence-b", "upload", "residency", "repo-policy", "wasm-fixtures", "engine-pairs", "engine-pairs-b", "rust-fixtures", "rust-wasm", "rust-wasm-b", "rust-admission", "rust-tls", "rust-tls-b", "rust-budget", "rust-writes-a", "rust-writes-b", "rust-cadence-a", "rust-cadence-b", "rust-owner-a", "rust-owner-b", "rust-owner-c", "rust-owner-d", "rust-pool", "rust-mtu-a", "rust-mtu-b", "rust-discard", "rust-lifecycle", "rust-route", "rust-batch", "rust-load", "rust-early", "rust-handles", "rust-reexec", "rust-tunnel", "rust-sink", "rust-ingress", "rust-quinn-data", "rust-ancillary", "rust-handoff", "rust-mailbox", "rust-drain", "rust-goaway", "rust-layout", "rust-bytes", "rust-token-log", "rust-load-open", "rust-packet-0", "rust-packet-1", "rust-packet-2", "rust-packet-3", "rust-packet-4", "rust-ack-cache", "rust-qpack", "rust-qpack-wire", "rust-pn", "rust-successor", "rust-peer-0", "rust-peer-1", "rust-peer-2", "rust-peer-3", "rust-peer-4", "rust-peer-5", "rust-peer-6", "rust-peer-7", "rust-snapshot", "rust-snapshot-b", "rust-ack-0", "rust-ack-1", "rust-ack-2", "rust-ack-3", "rust-ack-4", "rust-ack-5", "rust-ack-6", "rust-totals", "rust-line", "rust-line-b", "rust-tickets", "rust-ticket-wake", "rust-nanos", "rust-carry", "rust-frames", "rust-pacer", "rust-session", "rust-bridge", "rust-child", "rust-wire", "rust-wire-b", "rust-close", "rust-order", "rust-overlap", "rust-wait", "rust-wait-b", "rust-fork", "rust-quinn", "rust-codec-1", "rust-codec-2", "rust-codec-3", "rust-codec-4", "rust-codec-5", "rust-guide-0", "rust-guide-1", "rust-guide-2", "rust-guide-3", "rust-guide-4", "rust-guide-5", "rust-guide-6", "rust-guide-7", "rust-guide-8", "rust-guide-9", "rust-guide-10", "rust-guide-11", "rust-guide-12", "rust-guide-wasm", "rust-guide-ref", "rust-guide-13", "rust-guide-14", "rust-guide-15", "rust-guide-16", "rust-guide-17", "rust-guide-18", "rust-guide-19", "rust-guide-20", "rust-guide-21", "rust-guide-22", "rust-guide-23", "rust-guide-24", "rust-guide-25", "rust-guide-26", "rust-guide-27", "rust-guide-28", "rust-guide-29", "rust-guide-30", "rust-guide-31", "rust-guide-32", "rust-guide-33", "rust-guide-34", "rust-guide-35", "rust-guide-36", "rust-guide-37", "rust-guide-wasm-b", "rust-guide-wasm-c", "rust-guide-wasm-d", "rust-guide-ref-b", "rust-guide-ref-c", "rust-guide-ref-d", "rust-guide-ref-e", "rust-lint-policy", "rust-native-1", "rust-native-2", "rust-native-3", "rust-native-4"):
                selected = [i for i in ids if kind(i) == group]
                if not selected:
                    continue
                # Never compile ownership or ring substitutions into the live addon.
                work = Path(tmp).resolve() / group
                snapshot(work, revision, javascript=group in ("addon", "harness", "harness-b", "neighbors", "evidence", "evidence-b", "upload", "residency", "repo-policy", "wasm-fixtures", "engine-pairs", "engine-pairs-b", "rust-lint-policy"))
                settings = dict(env)
                if group in ("harness", "harness-b", "neighbors", "evidence", "evidence-b", "upload", "residency", "repo-policy"):
                    if any(harness.CASES[i][3].startswith(("tools/load/", "packages/")) for i in selected):
                        settings["WEBTRANSPORT_NATIVE_ADDON_PATH"] = str(compile_target(work, "addon", output, settings))
                elif group in ("wasm-fixtures", "engine-pairs", "engine-pairs-b"):
                    if any(needs_both_engines(harness.CASES[i][3]) for i in selected):
                        settings["WEBTRANSPORT_NATIVE_ADDON_PATH"] = str(compile_target(work, "addon", output, settings))
                    settings["WEBTRANSPORT_REQUIRE_WASM"] = "1"
                    if run(["bun", "run", "build:wasm"], work, settings, output / "fixtures.log", 480) != 0:
                        raise RuntimeError("wasm fixture build failed")
                elif group == "rust-pool" or not group.startswith("rust-"):
                    instrument(work, selected)
                    binaries = {}
                for number in selected:
                    if number in harness.CASES:
                        result = harness.probe(number, work, output, revision, settings, run)
                    else:
                        # Core tests and adapter tests are in different binaries.
                        target = rust_test_kind(RUST[number][0]) if group in ("native", "rust-pool") else group
                        if target not in binaries:
                            binaries[target] = compile_target(work, target, output, settings)
                        result = probe(number, binaries[target], work, output, revision)
                    print(json.dumps(result), file=ledger, flush=True)
                    print(number, result["disposition"], result["phases"], flush=True)
                    failed |= result["disposition"] not in ("killed", "equivalent")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())

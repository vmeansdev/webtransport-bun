#!/usr/bin/env python3
"""Bounded host-aggregate counter samples for the temporary scale campaign.

Samples only host-wide kernel state: UDP SNMP counters (/proc/net/snmp),
per-CPU softnet backlog drops (/proc/net/softnet_stat), the root cgroup's
CPU throttling counters (cpu.stat), and socket totals (/proc/net/sockstat).
Each sample records a wall and monotonic timestamp plus this process's
namespace ids. Every read is capped, softnet rows are capped, and the JSON
output has a fixed field set, so the sample stays bounded. A kernel file
that cannot be read is recorded as missing (never silently zero), and a
counter that moved backwards between the baseline and the totals sample is
recorded as reset. Nothing per-process is consulted and nothing outside the
output path is written. --self-test feeds synthetic kernel text through the
same parsers and checks missing, reset, and delta handling without needing
the kernel files.
"""

import argparse
import json
import os
import sys
import time

UDP_PATH = "/proc/net/snmp"
SOFTNET_PATH = "/proc/net/softnet_stat"
CPU_PATH = "/sys/fs/cgroup/cpu.stat"
SOCKSTAT_PATH = "/proc/net/sockstat"
NAMESPACE_NAMES = ("cgroup", "ipc", "mnt", "net", "pid", "user", "uts")
READ_CAP = 65536
SOFTNET_MAX_CPUS = 256
UDP_FIELDS = (
    "InDatagrams",
    "NoPorts",
    "InErrors",
    "OutDatagrams",
    "RcvbufErrors",
    "SndbufErrors",
)
CPU_FIELDS = ("nr_periods", "nr_throttled", "throttled_usec")


def read_capped(path, texts=None):
    """Return at most READ_CAP characters, or None when unreadable."""
    if texts is not None:
        return texts.get(os.path.basename(path))
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.read(READ_CAP)
    except OSError:
        return None


def parse_udp(text):
    """Pair the two Udp: lines of /proc/net/snmp into fixed fields."""
    if text is None:
        return {"missing": True}
    headers = None
    values = None
    for line in text.splitlines():
        if not line.startswith("Udp:"):
            continue
        parts = line.split()
        if headers is None:
            headers = parts[1:]
        else:
            values = parts[1:]
            break
    if headers is None or values is None or len(headers) != len(values):
        return {"missing": True}
    table = dict(zip(headers, values))
    sample = {}
    for field in UDP_FIELDS:
        try:
            sample[field.lower()] = int(table[field])
        except (KeyError, ValueError):
            return {"missing": True}
    return sample


def parse_softnet(text):
    """Sum softnet dropped frames (third column) across capped CPU rows."""
    if text is None:
        return {"missing": True}
    rows = [line for line in text.splitlines() if line.strip()]
    truncated = len(rows) > SOFTNET_MAX_CPUS
    dropped = 0
    counted = 0
    for line in rows[:SOFTNET_MAX_CPUS]:
        columns = line.split()
        if len(columns) < 3:
            return {"missing": True}
        try:
            dropped += int(columns[2], 16)
        except ValueError:
            return {"missing": True}
        counted += 1
    return {"dropped": dropped, "cpus": counted, "truncated": truncated}


def parse_cpu_stat(text):
    if text is None:
        return {"missing": True}
    table = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2:
            table[parts[0]] = parts[1]
    sample = {}
    for field in CPU_FIELDS:
        if field not in table:
            return {"missing": True}
        try:
            sample[field] = int(table[field])
        except ValueError:
            return {"missing": True}
    return sample


def parse_sockstat(text):
    """Pull the aggregate socket and UDP lines out of /proc/net/sockstat."""
    if text is None:
        return {"missing": True}
    sockets_used = None
    udp_inuse = None
    udp_mem = None
    for line in text.splitlines():
        parts = line.split()
        if parts and parts[0] == "sockets:":
            for left, right in zip(parts[1:], parts[2:]):
                if left == "used":
                    sockets_used = int(right)
        elif parts and parts[0] == "UDP:":
            for left, right in zip(parts[1:], parts[2:]):
                if left == "inuse":
                    udp_inuse = int(right)
                elif left == "mem":
                    udp_mem = int(right)
    if sockets_used is None or udp_inuse is None or udp_mem is None:
        return {"missing": True}
    return {"socketsUsed": sockets_used, "udpInUse": udp_inuse, "udpMem": udp_mem}


def namespace_ids():
    ids = {}
    for name in NAMESPACE_NAMES:
        try:
            ids[name] = os.readlink(f"/proc/self/ns/{name}")
        except OSError:
            ids[name] = "missing"
    return ids


def take_sample(texts=None):
    return {
        "epochNs": time.time_ns(),
        "monotonicNs": time.clock_gettime_ns(time.CLOCK_MONOTONIC),
        "namespaces": namespace_ids() if texts is None else texts.get("ns"),
        "udp": parse_udp(read_capped(UDP_PATH, texts)),
        "softnet": parse_softnet(read_capped(SOFTNET_PATH, texts)),
        "cpu": parse_cpu_stat(read_capped(CPU_PATH, texts)),
        "sockstat": parse_sockstat(read_capped(SOCKSTAT_PATH, texts)),
    }


def diff_group(before, after, gauge=False):
    """Per-counter delta; missing/reset explicit. Gauges get signed changes, never resets."""
    if before is None or after is None:
        return {"missing": True}
    if "missing" in before or "missing" in after:
        return {"missing": True}
    result = {}
    for key, after_value in after.items():
        before_value = before.get(key)
        if not isinstance(after_value, int):
            continue
        if not isinstance(before_value, int):
            result[key] = {"missing": True}
        elif gauge:
            result[key] = {"gaugeDelta": after_value - before_value}
        elif after_value < before_value:
            result[key] = {"reset": True, "before": before_value}
        else:
            result[key] = {"delta": after_value - before_value}
    return result


def build_document(baseline_path, texts=None):
    after = take_sample(texts)
    document = {"schema": "host-counters-v1", "sample": after}
    try:
        with open(baseline_path, "r", encoding="utf-8") as handle:
            document["baseline"] = json.loads(handle.read(READ_CAP))
    except (OSError, ValueError):
        document["baselineMissing"] = True
    if "baseline" in document and isinstance(document["baseline"], dict):
        baseline = document["baseline"].get("sample")
        document["delta"] = {
            "udp": diff_group(baseline.get("udp") if baseline else None, after["udp"]),
            "softnet": diff_group(
                baseline.get("softnet") if baseline else None, after["softnet"]
            ),
            "cpu": diff_group(baseline.get("cpu") if baseline else None, after["cpu"]),
            "sockstat": diff_group(
                baseline.get("sockstat") if baseline else None,
                after["sockstat"],
                gauge=True,
            ),
        }
    return document


def self_test():
    texts = {
        "snmp": (
            "Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors "
            "SndbufErrors InCsumErrors IgnoredMulti\n"
            "Udp: 10 2 3 40 5 6 7 8\n"
        ),
        "softnet_stat": "\n".join(
            [
                "00000001 00000000 00000002 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000",
                "00000003 00000000 00000004 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000",
            ]
        ),
        "cpu.stat": "nr_periods 100\nnr_throttled 7\nthrottled_usec 4500\n",
        "sockstat": "sockets: used 200\nUDP: inuse 4 mem 12\n",
        "ns": {"net": "net:[1]", "mnt": "mnt:[2]"},
    }
    sample = take_sample(texts)
    assert sample["udp"] == {
        "indatagrams": 10,
        "noports": 2,
        "inerrors": 3,
        "outdatagrams": 40,
        "rcvbuferrors": 5,
        "sndbuferrors": 6,
    }, sample["udp"]
    assert sample["softnet"] == {"dropped": 6, "cpus": 2, "truncated": False}
    assert sample["cpu"] == {"nr_periods": 100, "nr_throttled": 7, "throttled_usec": 4500}
    assert sample["sockstat"] == {"socketsUsed": 200, "udpInUse": 4, "udpMem": 12}

    missing = take_sample({})
    assert missing["udp"] == {"missing": True}
    assert missing["softnet"] == {"missing": True}
    assert missing["cpu"] == {"missing": True}
    assert missing["sockstat"] == {"missing": True}

    assert diff_group({"a": 10}, {"a": 14}) == {"a": {"delta": 4}}
    assert diff_group({"a": 10}, {"a": 4}) == {"a": {"reset": True, "before": 10}}
    assert diff_group({"a": 10}, {"a": 4}, gauge=True) == {"a": {"gaugeDelta": -6}}
    assert diff_group({"a": 10}, {"a": 14}, gauge=True) == {"a": {"gaugeDelta": 4}}
    assert diff_group({"a": 10}, None) == {"missing": True}
    assert diff_group(None, {"a": 4}) == {"missing": True}

    document = build_document("/definitely/not/here")
    assert document.get("baselineMissing") is True
    assert "delta" not in document
    assert "schema" in document and "sample" in document
    print("host-counters self-test ok")


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("output", nargs="?", help="path to write the JSON sample")
    parser.add_argument(
        "--baseline",
        help="path to a previous sample to diff against (recorded missing if absent)",
    )
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args(argv)
    if args.self_test:
        self_test()
        return 0
    if args.output is None:
        parser.error("output path required unless --self-test")
    document = (
        build_document(args.baseline)
        if args.baseline
        else {"schema": "host-counters-v1", "sample": take_sample()}
    )
    with open(args.output, "w", encoding="utf-8") as handle:
        json.dump(document, handle, sort_keys=True)
        handle.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

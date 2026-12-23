#!/usr/bin/env python3
"""Deterministic offline controls for procfs-observer (OBS39).

Builds a synthetic procfs/cgroup tree in a fresh temp dir and drives the
real observer binary against it, asserting: read truncation, counter reset,
socket-inode reuse after FD close, disappearing process, cleanup/exit on
SIGTERM (partial output preserved, exit 0), and policy mutations (unsafe
cgroup path rejected, gauge mem/memory variant accepted). Missing values
must stay "missing", never zero. Prints PASS/FAIL per control; exit 0 only
when every control passes. OBS47 controls: pair-verified observer self
identity (excluded when pid+starttime match, never exempt when stale),
real loopback UDP siblings held open with no traffic attributed by the
real observer, a vanishing external FD never re-attributed, self
UDP/children checks, and cpu.max kept literal + parsed into quota (max or
numeric) and period with malformed distinct from missing. All bounded
offline fixtures on real or synthetic procfs; no campaign runs.
"""
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time

ROOT = os.environ.get("OBS39_SELFTEST_DIR") or tempfile.mkdtemp(prefix="obs39-selftest.")
PROC = os.path.join(ROOT, "proc")
SYS = os.path.join(ROOT, "sys")
OUT = os.path.join(ROOT, "out.jsonl")
FAILURES = []
UDP4000 = ("   sl  local_address rem_address   st "
           "tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
           "0: 0100007F:1F90 00000000:0000 07 00000000:00000000 00:00000000"
           " 00000000 1000        0 555 1 0 0 2 0\n"
           "1: 0100007F:1F91 00000000:0000 07 00000000:00000000 00:00000000"
           " 00000000 1000        0 556 1 0 0 2 0\n"
           "2: 0100007F:1F92 00000000:0000 07 00000000:00000000 00:00000000"
           " 00000000 1000        0 777 1 0 0 2 0\n"
           "3: 00000000:1F90 00000000:0000 07 00000000:00000000 00:00000000"
           " 00000000 1000 0 4421 2 0000000000000000 123\n"
           "4: 0000007F:1234 00000000:0000 07 00000000:00000000 00:00000000"
           " 00000000 1000 0 4422 2 0000000000000000 55\n")
os.environ["OBS39_PROC_ROOT"] = PROC
os.environ["OBS39_SYS_ROOT"] = SYS
os.environ["OBS39_INTERVAL_S"] = "0.2"
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import importlib
obs = importlib.import_module("procfs-observer-readers")
observer = importlib.import_module("procfs-observer")


def ck(name, cond):
    print(("PASS " if cond else "FAIL ") + name)
    if not cond:
        FAILURES.append(name)


def mkdir(path):
    os.makedirs(path, exist_ok=True)
    return path


def write(path, text):
    mkdir(os.path.dirname(path))
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text)


def stat_line(pid, ppid, comm, starttime, utime=0):
    tail = ["S", str(ppid)] + ["0"] * 8 + [str(utime), "0", "0", "0", "0", "0", "1", "0", "0", str(starttime)]
    return f"{pid} ({comm}) " + " ".join(tail) + "\n"


def build():
    net_path = os.path.join(PROC, "4000/ns/net")
    write(net_path, "")
    for pid in (4001, 4002, 4010):
        mkdir(f"{PROC}/{pid}/ns")
        os.link(net_path, os.path.join(PROC, str(pid), "ns/net"))
    # anchor: unsafe cgroup path (policy mutation), no sockets
    write(f"{PROC}/4000/stat", stat_line(4000, 1, "bash", 111))
    write(f"{PROC}/4000/status", "Cpus_allowed_list:\t0-3\nVmRSS:\t500 kB\n")
    write(f"{PROC}/4000/cgroup", "0::evil/../x!\n")
    mkdir(f"{PROC}/4000/fd")
    write(f"{PROC}/4000/smaps_rollup", "Rss: 500 kB\nPss: 250 kB\n")
    write(f"{PROC}/4000/schedstat", "900 100 5\n")
    # bun child: owns socket inode 555 and the net tables
    write(f"{PROC}/4001/stat", stat_line(4001, 4000, "bun", 222))
    write(f"{PROC}/4001/status", "Cpus_allowed_list:\t0-3\nVmRSS:\t900 kB\n")
    write(f"{PROC}/4001/cgroup", "0::/foo\n")
    mkdir(f"{PROC}/4001/fd")
    os.symlink("socket:[555]", f"{PROC}/4001/fd/3")
    os.symlink("socket:[556]", f"{PROC}/4001/fd/4")
    write (f"{PROC}/4001/smaps_rollup", "Rss: 900 kB\nAnonymous: 400 kB\n" "Pss: 600 kB\nPss_File: 20 kB\n")
    write(f"{PROC}/4001/schedstat", "800 40 3\n")
    # load-client child: oversized smaps_rollup (truncation control)
    write(f"{PROC}/4002/stat", stat_line(4002, 4000, "load-client", 333))
    write(f"{PROC}/4002/status", "Cpus_allowed_list:\tall\nVmRSS:\t700 kB\n")
    write(f"{PROC}/4002/cgroup", "0::/foo-sub\n")
    mkdir(f"{PROC}/4002/fd")
    os.symlink("socket:[777]", f"{PROC}/4002/fd/7")
    write(f"{PROC}/4002/smaps_rollup", "x" * ((4 << 20) + 1))
    write(f"{PROC}/4002/schedstat", "700\n")
    # sleep grandchild: no optional files at all (missing-never-zero)
    write(f"{PROC}/4010/stat", stat_line(4010, 4000, "sleep", 444))
    write(f"{PROC}/4010/cgroup", "0::\n")
    mkdir(f"{PROC}/4010/fd")
    # reuse-canary helper: starttime is bumped during the mutation phase
    write(f"{PROC}/4003/stat", stat_line(4003, 4001, "helper", 777))
    mkdir(f"{PROC}/4003/fd")
    # OBS47: external FD holder whose FD vanishes mid-run, plus cpu.max
    # numeric / malformed / missing fixtures
    for pid, path in ((4006, "/foo"), (4007, "/foo-num"),
                      (4008, "/foo-bad"), (4009, "/foo-empty")):
        write(f"{PROC}/{pid}/stat", stat_line(pid, 4000, "sleep", 5000 + pid))
        write(f"{PROC}/{pid}/cgroup", f"0::{path}\n")
        mkdir(f"{PROC}/{pid}/fd")
        mkdir(f"{PROC}/{pid}/ns")
        os.link(net_path, os.path.join(PROC, str(pid), "ns/net"))
    os.symlink("socket:[4422]", f"{PROC}/4006/fd/9")
    write(f"{SYS}/foo-num/cpu.stat",
          "usage_usec 1000\nnr_throttled 0\nthrottled_usec 0\n")
    write(f"{SYS}/foo-num/cpu.max", "250000 100000\n")
    write(f"{SYS}/foo-bad/cpu.max", "max max\n")
    mkdir(f"{SYS}/foo-empty")
    # net tables (only under the anchor: first netns representative)
    write(f"{PROC}/4000/net/udp", UDP4000)
    write(f"{PROC}/4000/net/udp6", "  sl  local_address "
          "rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid"
          " timeout inode\n")
    write(f"{PROC}/4000/net/snmp", "Udp: InDatagrams NoPorts InErrors"
          " OutDatagrams RcvbufErrors SndbufErrors\nUdp: 100 0 4 60 1 0\n")
    write (f"{PROC}/4000/net/netstat", "Ext: InReceiveErrors InSendErrors" " RcvbufErrors\nExt: 1 2 3\n")
    write (f"{PROC}/4000/net/sockstat", "sockets: used 40\nUDP: inuse 2" " memory 3\n")
    write(f"{PROC}/pressure/cpu", "some avg10=0.10 avg60=0.20 avg300=0.30"
          " total=10\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n")
    write (f"{PROC}/pressure/memory", "some avg10=0.00 avg60=0.00 avg300" "=0.00 total=0\n")
    write(f"{PROC}/pressure/io", "unreadable-marker\n")
    os.symlink(f"{PROC}/4000", os.path.join(PROC, "self"))
    write (f"{SYS}/foo/cpu.stat", "usage_usec 5000\nnr_throttled 0\n" "throttled_usec 0\n")
    write(f"{SYS}/foo/cpu.max", "max 100000\n")
    mkdir(f"{SYS}/foo-sub")
    write(f"{SYS}/foo-sub/cpu.stat", "usage_usec 9000\nnr_throttled 1\n" "throttled_usec 5\n")
    write(f"{SYS}/foo-sub/cpu.max", "max 200000\n")


def read_lines(path=OUT):
    try:
        with open(path, encoding="utf-8") as handle:
            raw = handle.read()
    except OSError:
        return []
    out = []
    for line in raw.splitlines():
        try:
            out.append(json.loads(line))
        except json.JSONDecodeError:
            out.append({"type": "unparseable"})
    return out


def wait_samples(minimum, deadline=15.0, path=OUT):
    end = time.monotonic() + deadline
    while time.monotonic() < end:
        lines = [l for l in read_lines(path) if l.get("type") == "sample"]
        if len(lines) >= minimum:
            return lines
        time.sleep(0.1)
    return [l for l in read_lines(path) if l.get("type") == "sample"]


class SpyOS:
    """Shadows the readers module's os global to record REAL read sizes;
    chunk= makes os.read return short chunks, fail_after= raises midstream."""
    def __init__(self, chunk=None, fail_after=None):
        self.requests, self.pending, self.eof = [], {}, 0
        self.chunk, self.fail_after = chunk, fail_after
    def __getattr__(self, name):
        return getattr(os, name)
    def open(self, path, flags, *more):
        fd = os.open(path, flags, *more)
        if self.chunk is not None:
            blob, off = bytearray(), 0
            while True:
                piece = os.pread(fd, 65536, off)
                if not piece:
                    break
                blob += piece
                off += len(piece)
            self.pending[fd] = (bytes(blob), 0)
        return fd
    def read(self, fd, size):
        self.requests.append(size)
        if self.fail_after is not None and len(self.requests) > self.fail_after:
            raise OSError("midstream read failure")
        if self.chunk is None:
            value = os.read(fd, size)
        else:
            blob, at = self.pending[fd]
            take = blob[at:at + min(size, self.chunk)]
            self.pending[fd] = (blob, at + len(take))
            value = take
        if not value:
            self.eof += 1
        return value
    def close(self, fd):
        self.pending.pop(fd, None)
        os.close(fd)


def unit_negatives():
    big = os.path.join(PROC, "big.bin")
    write(big, "x" * 100)
    spy, real = SpyOS(), obs.os
    obs.os = spy
    try:
        b = [obs.SAMPLE_CAP - 2, 0]
        text, status = obs.read(big, b)
        ck("spy-read-requests-remaining-cap-only",
           spy.requests == [2] and text == "xx" and status == "truncated"
           and b[0] == obs.SAMPLE_CAP)
        spy.requests.clear()
        full, status2 = obs.read(big, [0, 0])
        ck("spy-full-budget-read-requests-allowed-only",
           spy.requests == [obs.READ_CAP, obs.READ_CAP - 100]
           and status2 == "ok"
           and len(full) == 100 and spy.eof == 1)
        chunky = SpyOS(chunk=4)
        obs.os = chunky
        text_c, status_c = obs.read(big, [0, 0])
        ck("short-reads-looped-to-honest-complete",
           status_c == "ok" and len(text_c) == 100
           and len(chunky.requests) >= 26 and chunky.eof >= 1
           and all(r <= obs.READ_CAP for r in chunky.requests))
        flaky = SpyOS(chunk=4, fail_after=1)
        obs.os = flaky
        b_f = [0, 0]
        text_f, status_f = obs.read(big, b_f)
        ck("midstream-read-error-fails-closed", status_f == "truncated" and text_f == "xxxx" and b_f[0] == 4)
    finally:
        obs.os = real
    b3 = [obs.SAMPLE_CAP, 0]
    spy.requests.clear()
    obs.os = spy
    missing_text, status3 = obs.read(big, b3)
    obs.os = real
    ck("exhausted-budget-never-opens",
       status3 == "budget" and missing_text is None
       and b3[0] == obs.SAMPLE_CAP and spy.requests == [])
    mkdir(f"{PROC}/fdtest/fd")
    for i in (1, 2, 3):
        os.symlink(f"socket:[90{i}]", f"{PROC}/fdtest/fd/{i}")
    b4 = [0, obs.FD_CAP - 1]
    socks, status4 = obs.fd_sockets("fdtest", b4)
    ck("fd-discovery-bounded-by-remaining-budget", status4 == "truncated" and b4[1] == obs.FD_CAP and len(socks) == 1)


def main():
    build()
    unit_negatives()
    shutil.rmtree(f"{PROC}/fdtest")
    os.remove(os.path.join(PROC, "big.bin"))
    env = dict(os.environ, OBS39_PROC_ROOT=PROC, OBS39_SYS_ROOT=SYS,
               OBS39_INTERVAL_S="0.2", OBS39_CPU_S="1", OBS39_WALL_S="30")
    proc = subprocess.Popen(
        [sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "procfs-observer.py"), "--out", OUT,
         "--parent-pid", "4000"], env=env)
    first = wait_samples(2)
    # mutations: counter reset, socket FD closed (reuse), process vanishes,
    # gauge mem-variant
    write(f"{PROC}/4000/net/snmp", "Udp: InDatagrams NoPorts InErrors"
          " OutDatagrams RcvbufErrors SndbufErrors\nUdp: 5 0 1 30 1 0\n")
    write (f"{PROC}/4000/net/sockstat", "sockets: used 41\nUDP: inuse 4" " mem 9\n")
    os.remove(f"{PROC}/4001/fd/3")
    os.remove(f"{PROC}/4001/fd/4")
    os.remove(f"{PROC}/4006/fd/9")
    os.symlink("socket:[556]", f"{PROC}/4001/fd/6")
    write(f"{PROC}/4003/stat", stat_line(4003, 4001, "helper", 1111))
    shutil.rmtree(f"{PROC}/4010")
    later = wait_samples(5)
    proc.send_signal(signal.SIGTERM)
    rc = proc.wait(timeout=10)
    lines = read_lines()
    samples = [l for l in lines if l.get("type") == "sample"]
    header = lines[0] if lines else {}
    final = lines[-1] if lines else {}
    def procs(sample):
        return {p["pid"]: p for p in sample["processes"]}
    def net(sample):
        return sample["nets"][0]
    ck("exit-zero-after-term", rc == 0)
    ck("all-lines-parse", all(l.get("type") != "unparseable" for l in lines))
    ck ("header-and-final-present", header.get ("type") == "header" and final.get ("type") == "final")
    ck ("cpu-hard-cap-is-rlimit", header.get ("cpuHardCap") == "rlimit-cpu" and header.get ("cpuHardCapValueS") == 1)
    ck("term-yields-partial-signalled-final", final.get("stopReason") == "signalled" and final.get("partial") is True)
    ck("term-final-counts-complete-rows-only",
       final.get("samples") == len(samples) and final.get("earlySamples", -1) == 0
       and final.get("lateSamples", -1) == 0 and isinstance(final.get("skippedSlots"), int))
    ck("bounded-output-file", os.path.getsize(OUT) < (8 << 20))
    s2 = procs(first[-1]) if first else {}
    ck("roles-classified-by-comm",
       s2.get(4001, {}).get("role") == "campaign-bun"
       and s2.get(4002, {}).get("role") == "load-client"
       and s2.get(4010, {}).get("role") == "descendant")
    ck ("truncation-detected", s2.get (4002, {}).get ("smaps", {}).get ("smapsStatus") == "truncated")
    ck("missing-never-zero",
       procs(first[0]).get(4010, {}).get("runNs") == "missing"
       and procs(first[0]).get(4010, {}).get("allowedCpus") == "missing"
       and procs(first[0]).get(4010, {}).get("smaps", {}).get("rssKb")
       == "missing")
    ck("policy-unsafe-cgroup-rejected",
       s2.get(4000, {}).get("cgroupCpuStat") == "missing"
       and s2.get(4000, {}).get("cgroupInode") == "missing")
    ck("cgroup-dir-inodes-distinct-with-quotas",
       isinstance(procs(first[0]).get(4001, {}).get("cgroupInode"), int)
       and isinstance(procs(first[0]).get(4002, {}).get("cgroupInode"), int)
       and procs(first[0])[4001]["cgroupInode"] != procs(first[0])[4002]["cgroupInode"]
       and procs(first[0]).get(4002, {}).get("cgroupCpuMax", {}).get("state") == "ok"
       and procs(first[0]).get(4002, {}).get("cgroupCpuMax", {}).get("quota") == "max"
       and procs(first[0]).get(4002, {}).get("cgroupCpuMax", {}).get("period") == 200000
       and procs(first[0]).get(4002, {}).get("cgroupCpuMax", {}).get("literal") == "max 200000")
    ck("smaps-anon-field-parsed", procs(first[0]).get(4001, {}).get("smaps", {}).get("rssAnonKb") == 400)
    _ent = [e for s in first for n in s["nets"] for g in n["udpRows"] for e in g["entries"]]
    ck("udp-hex-ports-and-drops",
       any(e.get("port") == 8080 for e in _ent) and any(e.get("port") == 4660 for e in _ent)
       and any(e.get("inode") == 4421 and e.get("drops") == 123 for e in _ent))
    ck("safe-cgroup-stat-and-max-read",
       procs(first[0]).get(4001, {}).get("cgroupCpuStat", {}).get("usage_usec")
       == 5000
       and procs(first[0]).get(4001, {}).get("cgroupCpuMax", {}).get("state") == "ok"
       and procs(first[0]).get(4001, {}).get("cgroupCpuMax", {}).get("quota") == "max"
       and procs(first[0]).get(4001, {}).get("cgroupCpuMax", {}).get("period") == 100000
       and procs(first[0]).get(4001, {}).get("cgroupCpuMax", {}).get("literal") == "max 100000")
    ck("allowed-cpus-all-expands",
       procs(first[0]).get(4002, {}).get("allowedCpus") == 32
       or isinstance(procs(first[0]).get(4002, {}).get("allowedCpus"), int))
    attributed = [n for s in first for n in [net(s)]
                  for r in n["udpRows"] for r2 in r["entries"]
                  if r2.get("inode") == 555 and r2.get("state")
                  == "attributed" and r2.get("pid") == 4001]
    ck("fd-attribution-verified-before-close", len(attributed) >= 1)
    late = [net(s) for s in later[2:]] if len(later) > 2 else [net(later[-1])]
    reused = [r2 for n in late for r in n["udpRows"] for r2 in r["entries"]
              if r2.get("inode") == 555 and r2.get("state") == "ambiguous"]
    ck("reuse-after-close-ambiguous", len(reused) >= 1)
    changed = [r2 for n in late for r in n["udpRows"] for r2 in r["entries"]
               if r2.get("inode") == 556 and r2.get("state") == "ambiguous"
               and r2.get("identityChanged") is True]
    ck("identity-change-not-continuous", len(changed) >= 1)
    stable = [r2 for n in late for r in n["udpRows"] for r2 in r["entries"]
              if r2.get("inode") == 777 and r2.get("state") == "attributed"
              and r2.get("pid") == 4002]
    ck("unchanged-identity-stays-attributed", len(stable) >= 2)
    held4422 = [r2 for s in first for n in [net(s)] for r in n["udpRows"]
                for r2 in r["entries"]
                if r2.get("inode") == 4422 and r2.get("state") == "attributed"
                and r2.get("pid") == 4006]
    ck("external-held-fd-attributed-while-present", len(held4422) >= 1)
    gone_reattr = [r2 for n in late for r in n["udpRows"] for r2 in r["entries"]
                   if r2.get("inode") == 4422 and r2.get("state") == "attributed"]
    ck("vanished-external-fd-never-reattributed", gone_reattr == [])
    cmax7 = procs(first[0]).get(4007, {}).get("cgroupCpuMax", {})
    ck("cgroup-cpumax-numeric-parsed",
       cmax7.get("state") == "ok" and cmax7.get("quota") == 250000
       and cmax7.get("period") == 100000
       and cmax7.get("literal") == "250000 100000")
    cmax8 = procs(first[0]).get(4008, {}).get("cgroupCpuMax", {})
    ck("cgroup-cpumax-malformed-distinct-from-missing",
       cmax8.get("state") == "malformed" and cmax8.get("quota") == "missing"
       and cmax8.get("period") == "missing" and cmax8.get("literal") == "max max")
    cmax9 = procs(first[0]).get(4009, {}).get("cgroupCpuMax", {})
    ck("cgroup-cpumax-missing-distinct-from-malformed",
       cmax9.get("state") == "missing" and cmax9.get("literal") == "missing")
    ck("self-identity-recorded-and-observer-unobserved",
       header.get("selfPid") == proc.pid
       and isinstance(header.get("selfStarttime"), int)
       and header.get("selfUdp") == "none"
       and header.get("selfUdpStatus") == "ok"
       and all(s.get("selfIdentity") == {"pid": header.get("selfPid"),
                                         "starttime": header.get("selfStarttime")}
               and s.get("selfExcluded") is False
               and s.get("selfStalePidSeen") is False
               and s.get("selfChildren") == "none" for s in samples))
    resets = [n for n in late if "snmp.InDatagrams" in n["counterResets"]]
    ck("counter-reset-flagged", len(resets) >= 1)
    negative = [n["counterDeltas"]["snmp.InDatagrams"] for n in late
                if n["counterDeltas"].get("snmp.InDatagrams") == -95]
    ck("reset-delta-signed", len(negative) >= 1)
    gauges = [n["gauge"] for n in late]
    ck ("gauge-mem-variant-accepted", any (g.get ("udpMem") == 9 and g.get ("udpInUse") == 4 for g in gauges))
    gauge_keys = {"socketsUsed", "udpInUse", "udpMem", "gaugeStatus"}
    bad_gauge = [n["gauge"] for n in late if not set(n["gauge"]) <= gauge_keys]
    overlap = [n for n in late if set(n["gauge"]) & set(n["counters"])]
    if bad_gauge or overlap or not late:
        print("GAUGE-DIAG:", bad_gauge[:2], len(overlap), len(late))
    ck("gauge-and-counter-separated",
       bool(late) and not bad_gauge and not overlap
       and any("udpInUse" in n["gauge"] for n in late)
       and any("snmp.InDatagrams" in n["counters"] for n in late))
    reused = [m for s in later for m in s["missingProcesses"]
              if m.get("pid") == 4003 and m.get("reused") is True]
    ck("pid-reuse-fails-closed", len(reused) >= 1 and all(4003 not in procs(s) for s in later[2:]))
    gone = [m for s in later for m in s["missingProcesses"] if m.get("pid") == 4010 and m.get("missing") is True]
    ck("disappearing-process-recorded", len(gone) >= 1)
    ck ("disappearing-process-never-renumbers", all (4010 not in procs (s) for s in later[len (first):]))
    residual = [n for n in late if n["residualRows"] >= 1 and isinstance(n["sampleMonoNs"], int)]
    ck("residual-and-timing-retained", len(residual) >= 1)
    offenders = sorted({v for l in lines for v in walk_strings(l) if not (
            isinstance(v, str) and v in ALLOWED_STRINGS)})
    if offenders:
        print("STRING-DIAG:", offenders[:12])
    ck("no-arbitrary-strings-in-output", not offenders)
    rlimit_burn_control()
    truncated_table_control()
    stop_file_control()
    parse_self_units()
    self_identity_control()
    live_udp_control()
    cadence_controls()
    live_wall_cadence_control()
    if not os.environ.get("OBS39_SELFTEST_DIR"):
        shutil.rmtree(ROOT)
    print("FAILURES:", FAILURES if FAILURES else "none")
    return 1 if FAILURES else 0


def cadence_controls():
    """Deterministic fake-clock controls for the absolute-instant cadence
    engine: long interval, short/interrupted sleeps, overshoot, missed
    slots, stop/signal/cpu/deadline during waits, exact wall boundary,
    sample errors, and final counts restricted to complete records."""
    def new_stats():
        return {"samples": 0, "partial": False, "stopReason": "wall",
                "skippedSlots": 0, "earlySamples": 0, "lateSamples": 0,
                "firstSampleMonoNs": None, "lastSampleMonoNs": None}
    class Clock:
        def __init__(self): self.t = 0.0
        def now(self): return self.t
    def run(c, sample_fn, interval, wall, check=None, sleep=None):
        return observer.run_cadence(c.now, sleep or (lambda s: setattr(c, "t", c.t + s)),
                                    sample_fn, interval, wall,
                                    check or (lambda: None), 4.0, new_stats())
    def sampler(c, times, dt=0.05, fail_at=None):
        def fn(started, scheduled):
            if fail_at is not None and len(times) + 1 == fail_at:
                c.t += dt
                raise RuntimeError("mid-sample failure")
            times.append(started)
            c.t += dt
        return fn
    # Positive: 6s interval, samples land on EXACT absolute slots; wall
    # exhaustion is truncation: ALWAYS partial.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 18.0)
    ck("cad-long-interval-exact-absolute-slots",
       tms == [0.0, 6.0, 12.0] and st["samples"] == 3 and st["skippedSlots"] == 0
       and st["stopReason"] == "wall" and st["partial"] is True
       and st["earlySamples"] == 0 and st["lateSamples"] == 0
       and st["firstSampleMonoNs"] == 0 and st["lastSampleMonoNs"] == 12_000_000_000)
    # Negative control for the shipped bug: many 1s wakeups before the
    # target (old code slept once capped at 4s and sampled ~4s early).
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 18.0, sleep=lambda s: setattr(c, "t", c.t + min(s, 1.0)))
    ck("cad-short-sleeps-never-sample-early",
       tms == [0.0, 6.0, 12.0] and 4.0 not in tms and st["samples"] == 3)
    # Interrupted wakeups re-check the absolute target instead of giving up.
    c = Clock(); tms = []; calls = [0]
    def interrupted(s):
        calls[0] += 1
        if calls[0] <= 3:
            raise InterruptedError
        c.t += s
    st = run(c, sampler(c, tms), 6.0, 12.0, sleep=interrupted)
    ck("cad-interrupted-sleep-retries-to-target",
       tms == [0.0, 6.0] and calls[0] >= 6 and st["stopReason"] == "wall")
    # Slow sample overshoot: missed slots recorded, the next sample lands
    # on the next ALIGNED absolute slot — never a catch-up burst.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms, dt=13.5), 6.0, 20.0,
             check=lambda: "wall" if c.t >= 20.0 else None)
    ck("cad-slow-sample-skips-slots-no-catchup",
       tms == [0.0, 18.0] and st["samples"] == 2 and st["skippedSlots"] == 4
       and st["stopReason"] == "wall")
    # Stop file during a wait: no sample at the next slot, normal stop,
    # not partial.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 100.0,
             check=lambda: "stopped-file" if c.t >= 2.0 else None)
    ck("cad-stop-file-during-wait-normal-stop",
       tms == [0.0] and st["stopReason"] == "stopped-file" and st["partial"] is False)
    # Stop file after a slow sample that MISSED a slot: normal stop but
    # the grid was not delivered: partial.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms, dt=7.5), 6.0, 100.0,
             check=lambda: "stopped-file" if c.t >= 8.0 else None)
    ck("cad-stop-file-with-skipped-slot-is-partial",
       st["samples"] == 1 and st["skippedSlots"] == 1 and st["partial"] is True)
    # Signal during a wait: partial; samples counts complete records only.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 100.0,
             check=lambda: "signalled" if c.t >= 3.5 else None)
    ck("cad-signal-during-wait-partial-counts-complete-only",
       tms == [0.0] and st["samples"] == 1 and st["partial"] is True
       and st["stopReason"] == "signalled" and st["lastSampleMonoNs"] == 0.0)
    # Slot exactly at the wall deadline is never sampled.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 12.0)
    ck("cad-exact-wall-boundary-no-sample",
       tms == [0.0, 6.0] and st["stopReason"] == "wall" and st["lateSamples"] == 0
       and st["partial"] is True)
    # Sleep overshoot past the wall: still no late sample.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 6.5,
             check=lambda: "wall" if c.t >= 6.5 else None,
             sleep=lambda s: setattr(c, "t", c.t + s + 1.0))
    ck("cad-overshoot-past-wall-no-late-sample",
       tms == [0.0] and st["lateSamples"] == 0 and st["stopReason"] == "wall"
       and st["partial"] is True)
    # Negative: clock steps past the wall BETWEEN the top-of-loop check
    # and sample start — boundary guard must stop partial with NO
    # take_sample call at all (prevents the actual sample at boundary).
    c = Clock(); tms = []; calls = [0]
    def jumpy_now():
        calls[0] += 1
        return 1.0 if calls[0] <= 2 else 7.0
    st = observer.run_cadence(jumpy_now, lambda s: None, sampler(c, tms), 6.0,
                              6.5, lambda: None, 4.0, new_stats())
    ck("cad-wall-crossed-between-check-and-start-no-sample",
       tms == [] and st["samples"] == 0 and st["stopReason"] == "wall"
       and st["partial"] is True and st["lastSampleMonoNs"] is None)
    # Wait target is bounded by the wall: never oversleep past it.
    c = Clock(); slept = []
    observer.run_cadence(c.now, lambda s: (slept.append(s), setattr(c, "t", c.t + s)),
                         sampler(c, []), 6.0, 3.0, lambda: None, 4.0, new_stats())
    ck("cad-sleep-target-bounded-by-wall",
       all(t <= 3.0 for t in slept) and c.t <= 3.0)
    # CPU-budget stop observed between slices.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms), 6.0, 100.0,
             check=lambda: "cpu-budget" if c.t >= 6.2 else None)
    ck("cad-cpu-budget-stop-partial",
       tms == [0.0, 6.0] and st["stopReason"] == "cpu-budget" and st["partial"] is True)
    # Sample error mid-run: the failed attempt is NOT counted.
    c = Clock(); tms = []
    st = run(c, sampler(c, tms, fail_at=2), 6.0, 100.0)
    ck("cad-sample-error-partial-only-complete-counted",
       st["samples"] == 1 and st["partial"] is True and st["stopReason"] == "sample-error"
       and st["lastSampleMonoNs"] == 0.0)
    # sleep_until unit: lands exactly at the absolute target; stop wins.
    c = Clock()
    r = observer.sleep_until(6.0, c.now, lambda s: setattr(c, "t", c.t + min(s, 1.0)),
                             lambda: None, 4.0)
    ck("cad-sleep-until-absolute-arrival", r == "reached" and c.t == 6.0)
    c = Clock()
    r = observer.sleep_until(6.0, c.now, lambda s: setattr(c, "t", c.t + min(s, 1.0)),
                             lambda: "stopped-file" if c.t >= 2.0 else None, 4.0)
    ck("cad-sleep-until-stop-during-wait", r == "stopped-file" and c.t < 6.0)


def live_wall_cadence_control():
    """Live observer with a short interval and wall: final counts equal
    emitted complete rows, no sample at/past the wall, skippedSlots +
    samples covers every scheduled slot, cadence gaps respected."""
    fn = "procfs-observer.py"
    outp = os.path.join(ROOT, "wallcad.jsonl")
    env = dict(os.environ, OBS39_PROC_ROOT=PROC, OBS39_SYS_ROOT=SYS,
               OBS39_INTERVAL_S="0.6", OBS39_WALL_S="2.2", OBS39_CPU_S="1")
    p = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), fn),
                          "--out", outp, "--parent-pid", "4000"], env=env)
    rc = p.wait(timeout=12)
    lines = [json.loads(l) for l in open(outp, encoding="utf-8")]
    ss = [l for l in lines if l.get("type") == "sample"]
    fin = lines[-1] if lines and lines[-1].get("type") == "final" else {}
    mono = [s["monoNs"] for s in ss]
    gaps = [(b - a) / 10**9 for a, b in zip(mono, mono[1:])]
    if rc != 0 or len(ss) < 3:
        print("WALLCAD-DIAG:", rc, len(ss), fin)
    ck("live-wall-cadence-normal-stop-counts-match",
       rc == 0 and fin.get("stopReason") == "wall" and fin.get("partial") is True
       and fin.get("samples") == len(ss) and len(ss) >= 3
       and fin.get("skippedSlots", -1) + len(ss) == 4
       and fin.get("earlySamples", -1) == 0 and fin.get("lateSamples", -1) == 0)
    ck("live-wall-cadence-timing-truth",
       bool(gaps) and all(g >= 0.55 for g in gaps)
       and all(s.get("jitterMs", -999.0) >= -50.0 for s in ss)
       and fin.get("lastSampleMonoNs") == mono[-1]
       and -0.5 <= fin.get("wallRemainingS", -9.0) <= 0.5)


def wait_for_sample(path, pred, deadline=12.0):
    end = time.monotonic() + deadline
    while time.monotonic() < end:
        for s in (l for l in read_lines(path) if l.get("type") == "sample"):
            if pred(s):
                return s
        time.sleep(0.1)
    return None


def parse_self_units():
    """cpu.max grammar units + default caps + observer self-checks."""
    p = obs.parse_cpu_max
    ck("cpumax-unit-quota-max",
       p("max 100000\n", "ok") == {"state": "ok", "literal": "max 100000",
                                   "quota": "max", "period": 100000})
    ck("cpumax-unit-quota-numeric",
       p("250000 100000\n", "ok") == {"state": "ok", "literal": "250000 100000",
                                      "quota": 250000, "period": 100000})
    ck("cpumax-unit-malformed-not-missing",
       p("max", "ok")["state"] == "malformed"
       and p("", "ok")["state"] == "malformed"
       and p("junk max", "ok")["state"] == "malformed"
       and p("junk max", "ok")["literal"] == "invalid")
    ck("cpumax-unit-missing", p(None, "missing")["state"] == "missing")
    scrubbed = {k: v for k, v in os.environ.items() if not k.startswith("OBS39_")}
    code = ("import importlib, sys; sys.path.insert(0, sys.argv[1]); "
            "m = importlib.import_module('procfs-observer-readers'); "
            "print(m.INTERVAL, m.WALL_LIMIT, m.CPU_LIMIT_S)")
    out = subprocess.run([sys.executable, "-c", code,
                          os.path.dirname(os.path.abspath(__file__))],
                         capture_output=True, text=True, env=scrubbed)
    ck("defaults-interval-6s-wall-149s-cpu-1s",
       out.stdout.split()[:3] == ["6.0", "149.0", "1.0"])
    import socket
    held = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    held.bind(("127.0.0.1", 0))
    with_socket = obs.self_no_udp([0, 0])
    held.close()
    without_socket = obs.self_no_udp([0, 0])
    ck("self-udp-socket-detected-then-none",
       with_socket == {"udpSockets": "present", "status": "incomplete"}
       and without_socket == {"udpSockets": "none", "status": "ok"})
    ck("self-no-children-verified", obs.self_no_children([0, 0]) == "none")


def self_identity_control():
    """Observer's own PID present in the observed procfs: with the verified
    pid+starttime pair it must be excluded and the identity recorded in every
    sample; after a stale starttime (pid reuse) it must NOT be exempted."""
    out_path = os.path.join(ROOT, "selfid.jsonl")
    env_id = dict(os.environ, OBS39_PROC_ROOT=PROC, OBS39_SYS_ROOT=SYS,
                  OBS39_INTERVAL_S="0.2", OBS39_CPU_S="1", OBS39_WALL_S="30")
    ip = subprocess.Popen(
        [sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "procfs-observer.py"),
         "--out", out_path, "--parent-pid", "4000"], env=env_id)
    try:
        real_start = int(obs.tail_fields(open(f"/proc/{ip.pid}/stat").read())[1][19])
    except (OSError, IndexError):
        real_start = None
    ck("self-identity-observer-started", real_start is not None)
    if real_start is None:
        ip.terminate()
        ip.wait(timeout=10)
        return
    write(f"{PROC}/{ip.pid}/stat", stat_line(ip.pid, 4000, "python3", real_start))
    mkdir(f"{PROC}/{ip.pid}/fd")
    os.symlink("socket:[4421]", f"{PROC}/{ip.pid}/fd/9")
    excluded = wait_for_sample(out_path, lambda s: s.get("selfExcluded") is True)
    write(f"{PROC}/{ip.pid}/stat", stat_line(ip.pid, 4000, "python3", real_start + 777))
    stale = wait_for_sample(out_path, lambda s: s.get("selfStalePidSeen") is True)
    time.sleep(0.3)
    ip.send_signal(signal.SIGTERM)
    rc = ip.wait(timeout=10)
    lines = read_lines(out_path)
    head = lines[0] if lines else {}
    sm = [l for l in lines if l.get("type") == "sample"]
    identity = {"pid": ip.pid, "starttime": real_start}
    stale_index = sm.index(stale) if stale in sm else len(sm)
    attributed_self = [e for s in sm[:stale_index] for n in s["nets"]
                       for g in n["udpRows"] for e in g["entries"]
                       if e.get("state") == "attributed" and e.get("pid") == ip.pid]
    ck("self-header-identity-recorded",
       head.get("selfPid") == ip.pid and head.get("selfStarttime") == real_start)
    ck("self-pair-verified-excluded-identity-in-every-sample",
       excluded is not None and all(s.get("selfIdentity") == identity for s in sm))
    ck("self-identity-never-attributed-while-verified",
       attributed_self == [] and stale is not None)
    ck("stale-self-pid-not-exempt",
       stale is not None and stale.get("selfExcluded") is False
       and ip.pid in {p["pid"] for p in stale["processes"]})
    ck("self-identity-control-exit-zero", rc == 0)
    shutil.rmtree(f"{PROC}/{ip.pid}", ignore_errors=True)


def live_udp_control():
    """Bounded live control on the REAL /proc: loopback ephemeral UDP
    siblings (explicit AF_INET + SOCK_DGRAM; the default socket() is TCP
    and was the old negative-evidence trap), no traffic. Directly owned
    Popens only: no shell, no interpolation, no PID reads used to signal.
    Shutdown is the cooperative stop file plus a bounded reap of every
    owned child. Timeout, missing sample or ambiguous evidence fails."""
    d = os.path.dirname(os.path.abspath(__file__))
    a_txt = os.path.join(ROOT, "udp-close.txt")
    b_txt = os.path.join(ROOT, "udp-hold.txt")
    out_path = os.path.join(ROOT, "live.jsonl")
    stop_path = os.path.join(ROOT, "live.stop")
    close_py = os.path.join(ROOT, "udp-close.py")
    hold_py = os.path.join(ROOT, "udp-hold.py")
    write(close_py, "import os, socket, sys, time\n"
                    "s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
                    "s.bind(('127.0.0.1', 0))\n"
                    "open(sys.argv[1], 'w').write(f'{os.getpid()} {s.getsockname()[1]}\\n')\n"
                    "time.sleep(2.5)\n"
                    "s.close()\n"
                    "open(sys.argv[1], 'a').write(f'{int(time.monotonic_ns())}\\n')\n"
                    "time.sleep(4)\n")
    write(hold_py, "import os, socket, sys, time\n"
                   "s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
                   "s.bind(('127.0.0.1', 0))\n"
                   "open(sys.argv[1], 'w').write(f'{os.getpid()} {s.getsockname()[1]}\\n')\n"
                   "time.sleep(7)\n")
    live_env = {k: v for k, v in os.environ.items() if not k.startswith("OBS39_")}
    live_env.update({"OBS39_INTERVAL_S": "0.4", "OBS39_WALL_S": "20",
                     "OBS39_CPU_S": "1"})
    mine = os.getpid()
    ca = subprocess.Popen([sys.executable, close_py, a_txt], env=live_env)
    cb = subprocess.Popen([sys.executable, hold_py, b_txt], env=live_env)
    ip = subprocess.Popen([sys.executable, os.path.join(d, "procfs-observer.py"),
                           "--out", out_path, "--parent-pid", str(mine),
                           "--stop-file", stop_path], env=live_env)
    procs = [ca, cb, ip]

    def reap():
        write(stop_path, "")
        for p in procs:
            try:
                p.wait(timeout=6)
            except subprocess.TimeoutExpired:
                p.terminate()
                try:
                    p.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait(timeout=4)

    try:
        lim = time.monotonic() + 6.0

        def tokens(path, count):
            parts = []
            while time.monotonic() < lim:
                try:
                    parts = open(path).read().split()
                except OSError:
                    parts = []
                if len(parts) >= count:
                    return parts
                time.sleep(0.05)
            return parts

        aa, bb = tokens(a_txt, 3), tokens(b_txt, 2)
        # each fixture reports its OWN os.getpid(); that must be exactly the
        # owned Popen pid -- identity comes from our own child handles, never
        # from a passed-in or shell-read pid
        reported = (len(aa) == 3 and len(bb) == 2
                    and int(aa[0]) == ca.pid and int(bb[0]) == cb.pid)
        ck("live-siblings-reported", reported)
        if not reported:
            # ambiguous or missing fixture evidence must fail, never skip
            ck("live-header-self-pid-is-owned-observer", False)
            for nm in ("live-held-udp-sibling-attributed-by-real-observer",
                       "live-real-observer-self-excluded",
                       "live-vanishing-fd-never-reattributed",
                       "live-observer-final-stopped-file"):
                ck(nm, False)
            return
        pid_a, port_a, close_ns = int(aa[0]), int(aa[1]), int(aa[2])
        pid_b, port_b = int(bb[0]), int(bb[1])

        def entries(sample):
            return [e for n in sample["nets"] for g in n["udpRows"]
                    for e in g["entries"]]

        def attributed_to(sample, port, pid):
            return any(e.get("port") == port and e.get("state") == "attributed"
                       and e.get("pid") == pid for e in entries(sample))

        head = [l for l in read_lines(out_path) if l.get("type") == "header"]
        ck("live-header-self-pid-is-owned-observer",
           bool(head) and head[0].get("selfPid") == ip.pid)
        held = wait_for_sample(out_path, lambda s: attributed_to(s, port_b, pid_b), 6.0)
        closing = wait_for_sample(out_path, lambda s: attributed_to(s, port_a, pid_a), 6.0)
        self_ex = wait_for_sample(out_path, lambda s: s.get("selfExcluded") is True, 6.0)
        post = []
        pend = time.monotonic() + 6.0
        while time.monotonic() < pend:
            post = [s for s in (l for l in read_lines(out_path) if l.get("type") == "sample")
                    if isinstance(s.get("monoNs"), int)
                    and s["monoNs"] > close_ns + 1_000_000_000]
            if len(post) >= 3:
                break
            time.sleep(0.2)
        write(stop_path, "")
        try:
            rc_ip = ip.wait(timeout=8)
        except subprocess.TimeoutExpired:
            ip.terminate()
            rc_ip = ip.wait(timeout=6)
        for p in (ca, cb):
            try:
                p.wait(timeout=6)
            except subprocess.TimeoutExpired:
                p.terminate()
                p.wait(timeout=6)
        all_lines = read_lines(out_path)
        all_samples = [l for l in all_lines if l.get("type") == "sample"]
        finals = [l for l in all_lines if l.get("type") == "final"]
        post = [s for s in all_samples
                if isinstance(s.get("monoNs"), int)
                and s["monoNs"] > close_ns + 1_000_000_000]
        ck("live-held-udp-sibling-attributed-by-real-observer",
           held is not None and closing is not None
           and sum(1 for s in all_samples if attributed_to(s, port_b, pid_b)) >= 2)
        ck("live-real-observer-self-excluded",
           self_ex is not None and bool(all_samples)
           and all(s.get("selfExcluded") is True for s in all_samples))
        ck("live-vanishing-fd-never-reattributed",
           len(post) >= 3
           and all(not any(e.get("port") == port_a for e in entries(s)) for s in post)
           and all(not any(e.get("pid") == pid_a and e.get("state") == "attributed"
                           for e in entries(s)) for s in post))
        ck("live-observer-final-stopped-file",
           rc_ip == 0 and bool(finals)
           and finals[-1].get("stopReason") == "stopped-file")
    finally:
        reap()


def rlimit_burn_control():
    """Huge socket tables force RLIMIT_CPU expiry (SIGXCPU), not polling."""
    write(f"{PROC}/4000/net/udp",
          " sl local rem st tx rx tr tm retr uid to inode\n"
          + "".join(f"{i}: 0100007F:{1024 + i % 40000:04X} 00000000:0000 07 "
                    "0 0 0 0 0 0 " + str(100000 + i) + " 1 0 0 2 0\n"
                    for i in range(40000)))
    burn_env = dict(os.environ, OBS39_PROC_ROOT=PROC, OBS39_SYS_ROOT=SYS,
                    OBS39_INTERVAL_S="0.01", OBS39_CPU_S="1",
                    OBS39_WALL_S="30")
    burn = subprocess.Popen(
        [sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "procfs-observer.py"), "--out",
         os.path.join(ROOT, "burn.jsonl"), "--parent-pid", "4000"],
        env=burn_env)
    rc = burn.wait(timeout=90)
    lines = [json.loads(l) for l in open(os.path.join(ROOT, "burn.jsonl"), encoding="utf-8")]
    samples = [l for l in lines if l.get("type") == "sample"]
    final = lines[-1] if lines and lines[-1].get("type") == "final" else {}
    if not (rc == 0 and samples and final.get("stopReason") == "cpu-budget"):
        print("BURN-DIAG:", rc, len(samples), final.get("stopReason"), final.get("samples"))
    ck("rlimit-cpu-hard-cap-terminates-observer",
       rc == 0 and 1 <= len(samples) <= 120
       and final.get("stopReason") == "cpu-budget"
       and final.get("samples") == len(samples))
    ck ("rlimit-row-overflow-flagged", any (n["rowOverflow"] is True for s in samples for n in s["nets"]))
    write(f"{PROC}/4000/net/udp", UDP4000)



def truncated_table_control():
    """Oversized udp table: read truncated, rows never attributed."""
    write(f"{PROC}/4090/net/udp", " sl local rem st tx tr retr uid to inode\n"
          + "".join(f"{i}: 0100007F:{2048 + i % 30000:04X} 00000000:0000 07 0 0 0 0"
                    f" 0 {60000 + i} 1 0 0 2 0\n" for i in range(70000)))
    write(f"{PROC}/4090/stat", stat_line(4090, 0, "anchor", 555))
    mkdir(f"{PROC}/4090/ns")
    os.link(f"{PROC}/4090/net/udp", f"{PROC}/4090/ns/net")
    tr_env = dict(os.environ, OBS39_PROC_ROOT=PROC, OBS39_SYS_ROOT=SYS,
                  OBS39_INTERVAL_S="0.2", OBS39_CPU_S="1", OBS39_WALL_S="30")
    tr_proc = subprocess.Popen(
        [sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "procfs-observer.py"),
         "--out", os.path.join(ROOT, "trunc.jsonl"), "--parent-pid", "4090"], env=tr_env)
    import time as _t
    _t.sleep(1.2)
    tr_proc.send_signal(signal.SIGTERM)
    tr_proc.wait(timeout=30)
    tls = [json.loads(l) for l in open(os.path.join(ROOT, "trunc.jsonl"), encoding="utf-8")]
    tsamp = [l for l in tls if l.get("type") == "sample"]
    trunc = [n for s in tsamp for n in s.get("nets", [])
             if any(g["status"] == "truncated" for g in n["udpRows"])]
    ck("truncated-table-never-attributed", len(trunc) >= 1
       and all(n["attribution"]["attributed"] == 0 for n in trunc)
       and all(n["residualRows"] >= 1 for n in trunc))


def stop_file_control():
    """Cooperative stop file: clean final, partial false, rc 0."""
    stop_path = os.path.join(ROOT, "cooperative.stop")
    sf_env = dict(os.environ, OBS39_PROC_ROOT=PROC, OBS39_SYS_ROOT=SYS,
                  OBS39_INTERVAL_S="0.2", OBS39_CPU_S="1", OBS39_WALL_S="30")
    sf = subprocess.Popen(
        [sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "procfs-observer.py"),
         "--out", os.path.join(ROOT, "stopfile.jsonl"), "--parent-pid", "4000",
         "--stop-file", stop_path], env=sf_env)
    time.sleep(0.7)
    write(stop_path, "")
    rc = sf.wait(timeout=15)
    slines = [json.loads(l) for l in open(os.path.join(ROOT, "stopfile.jsonl"), encoding="utf-8")]
    sfinal = slines[-1] if slines and slines[-1].get("type") == "final" else {}
    ck("stop-file-cooperative-exit",
       rc == 0 and sfinal.get("stopReason") == "stopped-file"
       and sfinal.get("partial") is False and sfinal.get("samples", 0) >= 1
       and sfinal.get("skippedSlots", -1) == 0 and sfinal.get("earlySamples", -1) == 0)
    ck("stop-file-final-counts-complete-rows-only",
       sfinal.get("samples") == len([x for x in slines if x.get("type") == "sample"])
       and sfinal.get("earlySamples", -1) == 0 and sfinal.get("lateSamples", -1) == 0
       and isinstance(sfinal.get("skippedSlots"), int))


ALLOWED_STRINGS = {
    "ambiguous", "anchor", "attributed", "budget", "campaign-bun", "cap",
    "reused", "stopped-file",
    "complete", "cpu-budget", "descendant", "final", "gaugeStatus", "gone",
    "header", "incomplete", "load-client", "missing", "missing-netns",
    "observe", "ok", "partial", "rlimit-cpu", "sample", "shell-anchor",
    "signalled", "snmp.InDatagrams", "snmp.InErrors", "snmp.InCsumErrors",
    "snmp.NoPorts", "snmp.OutDatagrams", "truncated", "udp", "udp6",
    "unknown", "wall", "sample-error", "absolute-slices",
    "invalid", "malformed", "max", "max 100000", "max 200000", "250000 100000",
    "max max", "none", "present",
}


def walk_strings(node):
    if isinstance(node, dict):
        for value in node.values():
            yield from walk_strings(value)
    elif isinstance(node, list):
        for value in node:
            yield from walk_strings(value)
    elif isinstance(node, str):
        yield node


if __name__ == "__main__":
    sys.exit(main())

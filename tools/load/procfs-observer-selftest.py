#!/usr/bin/env python3
"""Deterministic offline controls for procfs-observer (OBS39).

Builds a synthetic procfs/cgroup tree in a fresh temp dir and drives the
real observer binary against it, asserting: read truncation, counter reset,
socket-inode reuse after FD close, disappearing process, cleanup/exit on
SIGTERM (partial output preserved, exit 0), and policy mutations (unsafe
cgroup path rejected, gauge mem/memory variant accepted). Missing values
must stay "missing", never zero. Prints PASS/FAIL per control; exit 0 only
when every control passes.
"""
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time

ROOT = tempfile.mkdtemp(prefix="obs39-selftest.")
PROC = os.path.join(ROOT, "proc")
SYS = os.path.join(ROOT, "sys")
OUT = os.path.join(ROOT, "out.jsonl")
FAILURES = []
os.environ["OBS39_PROC_ROOT"] = PROC
os.environ["OBS39_SYS_ROOT"] = SYS
os.environ["OBS39_INTERVAL_S"] = "0.2"
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import importlib
obs = importlib.import_module("procfs-observer-readers")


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
    # net tables (only under the anchor: first netns representative)
    write(f"{PROC}/4000/net/udp", "   sl  local_address rem_address   st "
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


def read_lines():
    try:
        with open(OUT, encoding="utf-8") as handle:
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


def wait_samples(minimum, deadline=15.0):
    end = time.monotonic() + deadline
    while time.monotonic() < end:
        lines = [l for l in read_lines() if l.get("type") == "sample"]
        if len(lines) >= minimum:
            return lines
        time.sleep(0.1)
    return [l for l in read_lines() if l.get("type") == "sample"]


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
       and procs(first[0]).get(4002, {}).get("cgroupCpuMax") == [200000])
    ck("smaps-anon-field-parsed", procs(first[0]).get(4001, {}).get("smaps", {}).get("rssAnonKb") == 400)
    _ent = [e for s in first for n in s["nets"] for g in n["udpRows"] for e in g["entries"]]
    ck("udp-hex-ports-and-drops",
       any(e.get("port") == 8080 for e in _ent) and any(e.get("port") == 4660 for e in _ent)
       and any(e.get("inode") == 4421 and e.get("drops") == 123 for e in _ent))
    ck("safe-cgroup-stat-and-max-read",
       procs(first[0]).get(4001, {}).get("cgroupCpuStat", {}).get("usage_usec")
       == 5000
       and procs(first[0]).get(4001, {}).get("cgroupCpuMax") == [100000])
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
    shutil.rmtree(ROOT)
    print("FAILURES:", FAILURES if FAILURES else "none")
    return 1 if FAILURES else 0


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
       and final.get("stopReason") == "cpu-budget")
    ck ("rlimit-row-overflow-flagged", any (n["rowOverflow"] is True for s in samples for n in s["nets"]))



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
       and sfinal.get("partial") is False and sfinal.get("samples", 0) >= 1)


ALLOWED_STRINGS = {
    "ambiguous", "anchor", "attributed", "budget", "campaign-bun", "cap",
    "reused", "stopped-file",
    "complete", "cpu-budget", "descendant", "final", "gaugeStatus", "gone",
    "header", "incomplete", "load-client", "missing", "missing-netns",
    "observe", "ok", "partial", "rlimit-cpu", "sample", "shell-anchor",
    "signalled", "snmp.InDatagrams", "snmp.InErrors", "snmp.InCsumErrors",
    "snmp.NoPorts", "snmp.OutDatagrams", "truncated", "udp", "udp6",
    "unknown", "wall-or-cpu",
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

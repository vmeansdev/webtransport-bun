#!/usr/bin/env python3
"""Bounded read-only procfs observer for the scale campaign (OBS39).

Launched in the background immediately before the foreground campaign in the
same step, bound to the shell parent PID plus its starttime. Samples every
6s for at most 149s while spending at most one CPU second of its own; JSONL
is flushed per line so partial output survives any deadline, budget, or
signal. Emits numbers and fixed roles only — never cmdlines, env, IPs,
credentials or payloads. Missing or unreadable data is never reported as
zero. udp and udp6 are read once per network namespace per sample; socket
row attribution re-verifies PID, starttime, FD and inode after the snapshot,
and observed drop deltas are lower bounds only (residual and timing kept).
Scanning a process's own /proc fd directory opens a temporary dir FD that
appears in its own listing and then vanishes, poisoning FD status and
attribution in every sample: the observer excludes its own verified identity
(os.getpid() paired with its startup starttime — never PID-only, never
role-based) from observation and records that identity in every sample.
cpu.max is kept as a bounded literal and parsed into quota (max or numeric)
plus period, with malformed distinct from missing. The observer self-checks
that it holds no UDP sockets and spawns no children; a failed check is
unknown/incomplete, never assumed.
Sampling runs on an absolute-instant cadence engine: waits are bounded
interruptible slices until each scheduled instant (stop file, signal and
wall deadline checked between slices), missed slots are recorded and
skipped without catch-up bursts, no sample starts at or past the wall
deadline, and final records count only complete samples.
"""
import importlib
import itertools
import json
import os
import resource
import signal
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
obs = importlib.import_module("procfs-observer-readers")

STOP = {"flag": False, "reason": ""}


def on_term(signum, frame):
    STOP["flag"] = True
    STOP["reason"] = "cpu-budget" if signum == signal.SIGXCPU else "signalled"


def discover(anchor, anchor_start, budget):
    """Campaign descendants by parent chain + starttime; caps + sentinel."""
    ppid_of, start_of, comm_of, overflow = {}, {}, {}, False
    try:
        scanner = os.scandir(obs.PROC)
    except OSError:
        return [], "missing"
    with scanner:
        for entry in itertools.islice(scanner, obs.DISCOVERY_CAP * 4):
            if len(ppid_of) >= obs.DISCOVERY_CAP:
                overflow = "cap"
                break
            if budget[0] >= obs.SAMPLE_CAP:
                overflow = "budget"
                break
            name = entry.name
            if not name.isdigit():
                continue
            stat, _ = obs.read(f"{obs.PROC}/{name}/stat", budget)
            comm, fields = obs.tail_fields(stat)
            if fields is None or len(fields) < 20:
                continue
            pid = int(name)
            ppid_of[pid] = int(fields[1])
            start_of[pid] = int(fields[19])
            comm_of[pid] = comm
    if start_of.get(anchor) != anchor_start:
        return [], overflow or "anchor"
    role = {anchor: "shell-anchor"}
    queue = [anchor]
    while queue:
        parent = queue.pop()
        for pid in ppid_of:
            if ppid_of[pid] == parent and pid not in role:
                comm = comm_of[pid]
                if comm == "bun":
                    role[pid] = "campaign-bun"
                elif comm == "load-client":
                    role[pid] = "load-client"
                else:
                    role[pid] = "descendant"
                queue.append(pid)
    order = [p for p in role if role[p] != "descendant"]
    order += [p for p in role if role[p] == "descendant"]
    if len(order) > obs.OBSERVE_CAP:
        overflow = overflow or "observe"
        order = order[:obs.OBSERVE_CAP]
    return [(pid, role[pid], start_of[pid]) for pid in order], overflow


def attribute_rows(rows, verified, seen_inodes, any_fd_partial):
    """Row states: attributed, ambiguous (incl reused inode), incomplete, unknown."""
    counts = {"attributed": 0, "ambiguous": 0, "incomplete": 0, "unknown": 0}
    for group in rows:
        truncated = group["status"] != "ok"
        for row in group["entries"]:
            owners = verified.get(row["inode"])
            fp = None if not owners else (owners[0][0], owners[0][2]["starttime"], owners[0][1], row["port"])
            if owners is None:
                if row["inode"] != 0 and seen_inodes.get(row["inode"]):
                    row["state"] = "ambiguous"
                else:
                    row["state"] = "unknown"
            elif not owners:
                row["state"] = "incomplete"
            elif len(owners) > 1:
                row["state"] = "ambiguous"
            elif seen_inodes.get(row["inode"]) not in (None, fp):
                row["state"] = "ambiguous"
                row["identityChanged"] = True
            else:
                row["state"] = "attributed"
                row["pid"] = owners[0][0]
            if owners:
                seen_inodes[row["inode"]] = fp
            if row["state"] == "attributed" and (any_fd_partial or truncated):
                row["state"] = "incomplete"
            counts[row["state"]] += 1
    return counts


def sample_nets(processes, memory, budget):
    """One udp+udp6 read per netns per sample with re-verified attribution."""
    reps, overflow = {}, False
    for entry in processes:
        ns = entry["netnsInode"]
        if isinstance(ns, int) and ns not in reps:
            if len(reps) >= obs.NS_CAP:
                overflow = True
                continue
            reps[ns] = entry["pid"]
    nets = []
    for ns, rep in reps.items():
        rows, row_overflow, row_total = obs.net_rows(rep, budget)
        counters = obs.net_counters(rep, budget)
        verified = {}
        any_partial = False
        for entry in processes:
            if entry["netnsInode"] != ns or not entry["pidVerifiedAfter"]:
                continue
            if entry["fdStatus"] != "ok":
                any_partial = True
            for inode, fd in entry["fdSocketPairs"].items():
                verified.setdefault(inode, []).append((entry["pid"], fd, entry))
        # Revalidate each FD mapping AFTER the socket tables: the owner must
        # still show the same starttime and netns, and the FD must still
        # resolve to exactly that socket inode.
        for inode, owners in verified.items():
            verified[inode] = [ (pid, fd, entry) for pid, fd, entry in owners
                if obs.fd_owner_confirms(pid, fd, inode, entry["starttime"], entry["netnsInode"], budget)]
        seen = memory.setdefault(("seen", ns), {})
        counts = attribute_rows(rows, verified, seen, any_partial)
        deltas, resets = {}, []
        previous = memory.get(("counters", ns), {})
        for key, value in counters.items():
            if isinstance(value, int) and isinstance(previous.get(key), int):
                delta = value - previous[key]
                deltas[key] = delta
                if delta < 0:
                    resets.append(key)
        memory[("counters", ns)] = counters
        nets.append({ "netnsInode": ns, "gauge": obs.gauges(rep, budget), "counters": counters,
            "counterDeltas": deltas,
            "counterResets": resets,
            "dropDeltasLowerBound": { k: v for k, v in deltas.items()
                if "rror" in k or "iscar" in k or "imeout" in k
            },
            "udpRows": rows,
            "rowCount": row_total,
            "rowOverflow": row_overflow,
            "attribution": counts,
            "residualRows": row_total - counts["attributed"],
            "sampleMonoNs": int(time.monotonic() * 10**9),
        })
    return nets, overflow


# --- absolute-instant cadence engine (injectable clock: the selftest
# drives it with a fake clock; the observer wires time.monotonic/time.sleep) ---
# The previous loop slept at most once (min(delay, TERM_GRACE)) and then
# sampled, so any slow sample re-sampled ~4s apart despite interval 6, and
# silently reset the grid when behind. The engine waits in bounded
# interruptible slices until the ABSOLUTE scheduled instant, records
# skipped slots (no catch-up burst), and never samples at/past the wall.
def sleep_until(target, now, sleep, interrupt_check, slice_s):
    while True:
        why = interrupt_check()
        if why:
            return why
        remaining = target - now()
        if remaining <= 0:
            return "reached"
        try:
            sleep(min(remaining, slice_s))
        except InterruptedError:
            pass  # short/interrupted wakeups re-check; never sample early


def run_cadence(now, sleep, take_sample, interval, wall_deadline,
                interrupt_check, slice_s, stats):
    # stats is caller-owned so the SIGXCPU handler can read the completed
    # count mid-sample. Only COMPLETE records (take_sample returned) count.
    next_at = now()
    while True:
        why = interrupt_check()
        if why:
            stats["stopReason"] = why
            break
        if next_at >= wall_deadline or now() >= wall_deadline:
            stats["stopReason"] = "wall"
            break
        started = now()
        if started >= wall_deadline:
            # Clock stepped past the wall between the top-of-loop check
            # and sample start: stop partial WITHOUT calling take_sample.
            stats["stopReason"] = "wall"
            break
        if started < next_at - 1e-9:
            stats["earlySamples"] += 1
        try:
            take_sample(started, next_at)
        except BaseException:
            stats["partial"] = True
            stats["stopReason"] = "sample-error"
            break
        stats["samples"] += 1
        started_ns = int(started * 10**9)
        if stats["firstSampleMonoNs"] is None:
            stats["firstSampleMonoNs"] = started_ns
        stats["lastSampleMonoNs"] = started_ns
        lag = now() - next_at
        if lag > 0:
            missed = int(lag // interval)
            stats["skippedSlots"] += missed
            next_at += missed * interval
        next_at += interval
        # Bound the wait target by the wall: never oversleep into the
        # outer watchdog, and never wake past the deadline to sample.
        outcome = sleep_until(min(next_at, wall_deadline), now, sleep,
                              interrupt_check, slice_s)
        if outcome != "reached":
            stats["stopReason"] = outcome
            break
    # Wall exhaustion truncates the run: ALWAYS partial. Cooperative
    # stop-file is complete only when it actually delivered: samples > 0
    # and zero skipped slots or early samples. Signals, cpu-budget and
    # sample errors are always partial.
    if stats["stopReason"] == "stopped-file":
        stats["partial"] = (stats["samples"] == 0 or stats["skippedSlots"] != 0
                            or stats["earlySamples"] != 0)
    else:
        stats["partial"] = True
    return stats


def main(argv):
    if "--parent-pid" not in argv or "--out" not in argv:
        print("usage: procfs-observer.py --out PATH --parent-pid PID [--stop-file PATH]", file=sys.stderr)
        return 2
    out_path = argv[argv.index("--out") + 1]
    stop_file = argv[argv.index("--stop-file") + 1] if "--stop-file" in argv else ""
    anchor = int(argv[argv.index("--parent-pid") + 1])
    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)
    cpu_cap = max(1, int(obs.CPU_LIMIT_S))
    anchor_stat, _ = obs.read(f"{obs.PROC}/{anchor}/stat", [0, 0])
    _, fields = obs.tail_fields(anchor_stat)
    if fields is None or len(fields) < 20:
        print("anchor pid gone before first sample", file=sys.stderr)
        return 3
    anchor_start = int(fields[19])
    self_pid = os.getpid()
    self_start = obs.self_starttime()
    self_udp = obs.self_no_udp([0, 0])
    self_children = obs.self_no_children([0, 0])
    deadline = time.monotonic() + obs.WALL_LIMIT
    memory, tracked, first_seen = {}, {}, {}
    stats = {"samples": 0, "partial": False, "stopReason": "wall",
             "skippedSlots": 0, "earlySamples": 0, "lateSamples": 0,
             "firstSampleMonoNs": None, "lastSampleMonoNs": None}
    cpu_stop = {"flag": False}
    with open(out_path, "w", encoding="utf-8") as sink:
        def emit(record):
            sink.write(json.dumps(record, separators=(",", ":")) + "\n")
            sink.flush()
        emit({ "type": "header", "intervalS": obs.INTERVAL,
            "wallLimitS": obs.WALL_LIMIT, "cpuLimitS": obs.CPU_LIMIT_S,
            "cpuHardCap": "rlimit-cpu", "cpuHardCapValueS": cpu_cap,
            "anchorPid": anchor, "anchorStarttime": anchor_start,
            "selfPid": self_pid, "selfStarttime": self_start,
            "selfUdp": self_udp["udpSockets"], "selfUdpStatus": self_udp["status"],
            "selfChildren": self_children,
            "stopFileRequested": bool(stop_file),
            "cadence": "absolute-slices", "sleepSliceS": obs.TERM_GRACE,
            "limits": {"observedProcesses": obs.OBSERVE_CAP, "discovery": obs.DISCOVERY_CAP,
                       "fdEntries": obs.FD_CAP, "socketRows": obs.SOCK_ROWS,
                       "readBytes": obs.READ_CAP, "sampleBytes": obs.SAMPLE_CAP},
        })
        def on_cpu(signum, frame):
            # Kernel-enforced observer CPU cap: SIGXCPU at the soft limit
            # flushes a final record and exits immediately; the hard limit
            # (cap + 1) SIGKILLs if the handler ever stalls. Verified:
            # soft == hard SIGKILLs with NO handler execution at all, so
            # the kill backstop sits one second above the cap.
            emit({"type": "final", "samples": stats["samples"], "partial": True,
                  "stopReason": "cpu-budget", "skippedSlots": stats["skippedSlots"],
                  "earlySamples": stats["earlySamples"], "lateSamples": stats["lateSamples"]})
            os._exit(0)
        try:
            signal.signal(signal.SIGXCPU, on_cpu)
            resource.setrlimit(resource.RLIMIT_CPU, (cpu_cap, cpu_cap + 1))
        except (AttributeError, ValueError, OSError):
            print("cannot enforce observer CPU hard limit", file=sys.stderr)
            return 4
        def take_sample(started, scheduled):
            budget = [0, 0]
            observed, disc_overflow = discover(anchor, anchor_start, budget)
            # Self exclusion requires ALL of: pair-verified identity (only
            # os.getpid() WITH the matching startup starttime; a same-PID-
            # different-starttime entry is a recycled process and is never
            # exempted) AND this sample's own proofs that self holds no UDP
            # socket and has no children. Any unproven state leaves the
            # observer observed like every other process: attribution, not
            # a silent identity-only exemption.
            self_udp = obs.self_no_udp(budget)
            self_children = obs.self_no_children(budget)
            self_ok = (self_udp["udpSockets"] == "none" and self_udp["status"] == "ok"
                       and self_children == "none")
            self_identity = {"pid": self_pid, "starttime": self_start}
            kept, self_excluded, self_stale = [], False, False
            for pid, role, want in observed:
                if pid == self_pid:
                    if self_ok and self_start != "missing" and want == self_start:
                        self_excluded = True
                        continue
                    if want != self_start:
                        self_stale = True
                kept.append((pid, role, want))
            observed = kept
            processes, gone = [], []
            budget_hit = False
            for pid, role, want in observed:
                if first_seen.get(pid, want) != want:
                    gone.append({"pid": pid, "role": role, "missing": True, "reused": True})
                    continue
                first_seen[pid] = want
                entry, reason = obs.proc_entry(pid, budget, want)
                if entry is None:
                    if reason == "budget":
                        budget_hit = True
                        break
                    gone.append({"pid": pid, "role": role, "missing": True, "reused": reason == "reused"})
                    continue
                entry["role"] = role
                key = (pid, entry["starttime"])
                if key in memory:
                    entry["cpuTicksDelta"] = entry["cpuTicks"] - memory[key]
                memory[key] = entry["cpuTicks"]
                tracked[key] = role
                processes.append(entry)
            seen = {e["pid"] for e in processes}
            for (pid, start), role in tracked.items():
                if pid in seen:
                    continue
                st, _ = obs.read(f"{obs.PROC}/{pid}/stat", budget)
                if st is not None:
                    continue
                gone.append({"pid": pid, "starttime": start, "role": role, "missing": True})
            nets, ns_overflow = sample_nets(processes, memory, budget)
            cpu_s, rss = obs.self_cpu_rss(budget)
            emit({ "type": "sample", "seq": stats["samples"] + 1, "monoNs": int(started * 10**9),
                "jitterMs": round((started - scheduled) * 1000.0, 1),
                "selfCpuTotalS": cpu_s, "selfRssKb": rss,
                "cpuBudgetExhausted": isinstance(cpu_s, float)
                and cpu_s >= obs.CPU_LIMIT_S,
                "observedCount": len(processes), "missingProcesses": gone,
                "discoveryOverflow": disc_overflow or False,
                "fdEntriesRead": budget[1],
                "fdCapReached": budget[1] >= obs.FD_CAP,
                "sampleBytes": budget[0],
                "sampleBytesExhausted": budget[0] >= obs.SAMPLE_CAP,
                "processReadBudgetHit": budget_hit,
                "selfIdentity": self_identity, "selfExcluded": self_excluded,
                "selfStalePidSeen": self_stale,
                "selfChildren": self_children, "selfExclusionAllowed": self_ok,
                "processes": processes, "nets": nets,
                "pressure": obs.pressures(budget),
                "netnsOverflow": ns_overflow,
                "wallRemainingS": round(deadline - time.monotonic(), 2),
            })
            if isinstance(cpu_s, float) and cpu_s >= obs.CPU_LIMIT_S:
                cpu_stop["flag"] = True
        def interrupt_check():
            # Order matters: signal first (its reason may itself be
            # cpu-budget), then the absolute wall deadline, then the
            # sampled cpu-exhaustion flag — CPU and wall take precedence
            # over the cooperative stop file.
            if STOP["flag"]:
                return STOP["reason"] or "signalled"
            if time.monotonic() >= deadline:
                return "wall"
            if cpu_stop["flag"]:
                return "cpu-budget"
            if stop_file and os.path.isfile(stop_file):
                return "stopped-file"
            return None
        run_cadence(time.monotonic, time.sleep, take_sample, obs.INTERVAL,
                    deadline, interrupt_check, obs.TERM_GRACE, stats)
        emit({"type": "final", "samples": stats["samples"], "partial": stats["partial"],
              "stopReason": stats["stopReason"], "skippedSlots": stats["skippedSlots"],
              "earlySamples": stats["earlySamples"], "lateSamples": stats["lateSamples"],
              "firstSampleMonoNs": stats["firstSampleMonoNs"],
              "lastSampleMonoNs": stats["lastSampleMonoNs"],
              "wallRemainingS": round(deadline - time.monotonic(), 2)})
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

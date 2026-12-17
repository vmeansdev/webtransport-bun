"""Bounded procfs readers for the OBS39 scale observer: capped, status-
tagged reads; missing data is never a value; only numbers/labels emit."""
import itertools
import os

PROC = os.environ.get("OBS39_PROC_ROOT", "/proc")
SYSROOT = os.environ.get("OBS39_SYS_ROOT", "/sys/fs/cgroup")
READ_CAP = 4 << 20
SAMPLE_CAP = 32 << 20
DISCOVERY_CAP = 1024
FD_CAP = 32768
SOCK_ROWS = 16384
HEXDIG = "0123456789abcdefABCDEF"
OBSERVE_CAP = 16
NS_CAP = 8
INTERVAL = float(os.environ.get("OBS39_INTERVAL_S", "6.0"))
WALL_LIMIT = float(os.environ.get("OBS39_WALL_S", "149.0"))
CPU_LIMIT_S = float(os.environ.get("OBS39_CPU_S", "1.0"))
TERM_GRACE = 4.0
SELF_FD_PROBE = 4096
CLK = os.sysconf("SC_CLK_TCK")


def read(path, budget):
    """Loop bounded unbuffered reads to EOF/cap; allowed fixed BEFORE the
    first read; midstream errors fail closed; ok needs EOF and len < allowed."""
    remaining = SAMPLE_CAP - budget[0]
    if remaining <= 0: return None, "budget"
    allowed = min(READ_CAP, remaining)
    data, eof, fd = bytearray(), False, None
    try:
        fd = os.open(path, os.O_RDONLY)
        while len(data) < allowed:
            chunk = os.read(fd, allowed - len(data))
            if not chunk:
                eof = True
                break
            data += chunk
    except OSError:
        if fd is None:
            return None, "missing"
    finally:
        if fd is not None:
            os.close(fd)
    budget[0] += len(data)
    return (bytes(data).decode("utf-8", "replace"), "ok" if eof and len(data) < allowed else "truncated")


def iter_dir(path, limit):
    names, truncated = [], False
    try:
        with os.scandir(path) as entries:
            for entry in itertools.islice(entries, limit + 1):
                if len(names) >= limit:
                    truncated = True
                    break
                names.append(entry.name)
    except OSError:
        return [], "missing"
    return names, truncated


def tail_fields(text):
    start, end = (text or "").find("("), (text or "").rfind(")")
    if text is None or start < 0 or end <= start:
        return None, None
    return text[start + 1:end], text[end + 2:].split()


def numbers(line):
    return [int(x) for x in line.split() if x.lstrip("-").isdigit()]


def kv_lines(text, wanted):
    pairs = (line.split() for line in (text or "").splitlines())
    return {p[0].rstrip(":"): p[1:] for p in pairs if p and p[0].rstrip(":") in wanted and p[1:]}


def count_cpus(spec):
    if not spec:
        return "missing"
    spec = f"0-{os.cpu_count() - 1}" if spec == "all" else spec
    total = 0
    for part in spec.split(","):
        lo, _, hi = part.partition("-")
        if not lo.isdigit():
            return "missing"
        total += int(hi or lo) - int(lo) + 1
    return total


def parse_smaps(text, status):
    want = {"Rss": "rssKb", "Anonymous": "rssAnonKb", "Pss": "pssKb", "Pss_File": "pssFileKb"}
    out = dict.fromkeys(want.values(), "missing")
    for line in (text or "").splitlines():
        key, _, rest = line.partition(":")
        rest = rest.strip().replace(" kB", "")
        if key in want and rest.isdigit():
            out[want[key]] = int(rest)
    out["smapsStatus"] = status
    return out


def fd_sockets(pid, budget):
    remaining = FD_CAP - budget[1]
    if remaining <= 0:
        return {}, "budget"
    fds, truncated = iter_dir(f"{PROC}/{pid}/fd", remaining)
    if truncated == "missing":
        return {}, "missing"
    status = "truncated" if truncated else "ok"
    budget[1] += len(fds)
    sockets = {}
    for fd in fds:
        try:
            target = os.readlink(f"{PROC}/{pid}/fd/{fd}")
        except OSError:
            status = "incomplete"
            continue
        if target.startswith("socket:[") and target[8:-1].isdigit():
            sockets[int(target[8:-1])] = int(fd) if fd.isdigit() else fd
    return sockets, status


def proc_entry(pid, budget, want_starttime=None):
    """One process's bounded readings; absent data stays 'missing'."""
    stat, stat_status = read(f"{PROC}/{pid}/stat", budget)
    _, fields = tail_fields(stat)
    if fields is None or len(fields) < 20:
        return None, "budget" if stat_status == "budget" else "gone"
    starttime = int(fields[19])
    if want_starttime is not None and starttime != want_starttime:
        return None, "reused"
    entry = { "pid": int(pid), "starttime": starttime, "cpuTicks": int(fields[11]) + int(fields[12]), }
    stext, sstatus = read(f"{PROC}/{pid}/status", budget)
    kv = kv_lines(stext, ("Cpus_allowed_list", "VmRSS"))
    entry["allowedCpus"] = (count_cpus(kv["Cpus_allowed_list"][0]) if "Cpus_allowed_list" in kv else "missing")
    entry["statusStatus"] = "missing" if stext is None else sstatus
    entry["vmRssKb"] = int(kv["VmRSS"][0]) if "VmRSS" in kv else "missing"
    roll, rstatus = read(f"{PROC}/{pid}/smaps_rollup", budget)
    entry["smaps"] = parse_smaps(roll, rstatus)
    sched, sched_status = read(f"{PROC}/{pid}/schedstat", budget)
    if sched is not None and numbers(sched):
        vals = numbers(sched)
        entry["runNs"] = vals[0]
        entry["runqueueWaitNs"] = vals[1] if len(vals) > 1 else "missing"
    else:
        entry["runNs"] = "missing"
        entry["runqueueWaitNs"] = "missing"
    entry["schedstatStatus"] = "missing" if sched is None else sched_status
    cgroup, cstatus = read(f"{PROC}/{pid}/cgroup", budget)
    entry["cgroupStatus"] = "missing" if cgroup is None else cstatus
    cpath = next((ln[3:] for ln in (cgroup or "").splitlines() if ln.startswith("0::")), None)
    safe = cpath is not None and (cpath == "/" or ( cpath.startswith("/") and all(
            seg not in ("", ".", "..") and
            all(ch.isalnum() or ch in "._-" for ch in seg)
            for seg in cpath.lstrip("/").split("/"))))
    if not safe:
        entry["cgroupInode"] = "missing"
        entry["cgroupCpuStat"] = "missing"
        entry["cgroupCpuMax"] = "missing"
    else:
        # Inode of the cgroup DIRECTORY under SYSROOT, never the proc file.
        try:
            entry["cgroupInode"] = os.stat(f"{SYSROOT}{cpath}").st_ino
        except OSError:
            entry["cgroupInode"] = "missing"
        stat_text, stat_status = read(f"{SYSROOT}{cpath}/cpu.stat", budget)
        wanted = ("usage_usec", "nr_throttled", "throttled_usec")
        entry["cgroupCpuStat"] = stat_status if stat_status != "ok" else {
            k: int(v[0]) for k, v in kv_lines(stat_text, wanted).items()}
        quota, qstatus = read(f"{SYSROOT}{cpath}/cpu.max", budget)
        entry["cgroupCpuMax"] = parse_cpu_max(quota, qstatus)
    try:
        entry["netnsInode"] = os.stat(f"{PROC}/{pid}/ns/net").st_ino
    except OSError:
        entry["netnsInode"] = "missing"
    sockets, fd_status = fd_sockets(pid, budget)
    entry["fdSocketPairs"] = sockets
    entry["fdStatus"] = fd_status
    after, _ = read(f"{PROC}/{pid}/stat", budget)
    _, af = tail_fields(after)
    entry["pidVerifiedAfter"] = af is not None and int(af[19]) == starttime
    return entry, "ok"


def fd_owner_confirms(pid, fd, inode, starttime, netns, budget):
    """Re-verify one FD mapping AFTER the socket tables were snapshotted."""
    stat, _ = read(f"{PROC}/{pid}/stat", budget)
    _, fields = tail_fields(stat)
    if fields is None or len(fields) < 20 or int(fields[19]) != starttime:
        return False
    try:
        if os.stat(f"{PROC}/{pid}/ns/net").st_ino != netns:
            return False
        target = os.readlink(f"{PROC}/{pid}/fd/{fd}")
    except OSError:
        return False
    return target == f"socket:[{inode}]"


def net_rows(rep, budget):
    rows, overflow, total = [], False, 0
    for proto in ("udp", "udp6"):
        text, status = read(f"{PROC}/{rep}/net/{proto}", budget)
        if text is None:
            rows.append({"proto": proto, "status": status, "rowCount": "missing", "entries": []})
            continue
        parsed = []
        for line in text.splitlines()[1:]:
            parts = line.split()
            if len(parts) < 10:
                continue
            if total >= SOCK_ROWS:
                overflow = True
                break
            total += 1
            port = parts[1].rpartition(":")[2]
            parsed.append({ "port": int(port, 16) if port and all(c in HEXDIG for c in port) else "missing",
                "inode": int(parts[9]) if parts[9].isdigit() else "missing",
                "drops": int(parts[12]) if len(parts) > 12 and parts[12].isdigit() else "missing",
            })
        rows.append({"proto": proto, "status": status, "rowCount": len(parsed), "entries": parsed})
    return rows, overflow, total


def net_counters(rep, budget):
    out = {}
    for name, key in (("snmp", "Udp:"), ("netstat", "Ext:")):
        text, status = read(f"{PROC}/{rep}/net/{name}", budget)
        if text is None:
            out[f"{name}Status"] = status
            continue
        lines = [line.split() for line in text.splitlines() if line.startswith(key)]
        for i in range(0, len(lines) - 1, 2):
            for k, v in zip(lines[i][1:], lines[i + 1][1:]):
                if v.lstrip("-").isdigit():
                    out[f"{name}.{k}"] = int(v)
    return out


def gauges(rep, budget):
    text, status = read(f"{PROC}/{rep}/net/sockstat", budget)
    if text is None:
        return {"gaugeStatus": status}
    out = {"gaugeStatus": status, "socketsUsed": "missing", "udpInUse": "missing", "udpMem": "missing"}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[0] == "sockets:" and parts[1] == "used" \
                and parts[2].isdigit():
            out["socketsUsed"] = int(parts[2])
        elif len(parts) >= 3 and parts[0] in ("UDP:", "udp:") \
                and parts[1] == "inuse":
            if parts[2].isdigit():
                out["udpInUse"] = int(parts[2])
            for i, token in enumerate(parts):
                if token in ("mem", "memory") and i + 1 < len(parts) \
                        and parts[i + 1].isdigit():
                    out["udpMem"] = int(parts[i + 1])
    return out


def parse_press(line):
    out = {}
    for part in line.split():
        key, _, value = part.partition("=")
        if value:
            out[key] = float(value) if "." in value else int(value)
    return out


def pressures(budget):
    out = {}
    for name in ("cpu", "memory", "io"):
        text, status = read(f"{PROC}/pressure/{name}", budget)
        lines = text.splitlines() if text else []
        out[name] = status if text is None else { "some": parse_press(lines[0]) if lines else "missing",
            "full": parse_press(lines[1]) if len(lines) > 1 else "missing"}
    return out


def self_starttime():
    _, fields = tail_fields(read("/proc/self/stat", [0, 0])[0])
    return int(fields[19]) if fields and len(fields) >= 20 else "missing"


def self_cpu_rss(budget):
    stat, _ = read("/proc/self/stat", budget)
    _, fields = tail_fields(stat)
    cpu_s = (int(fields[11]) + int(fields[12])) / CLK if fields else "missing"
    roll, _ = read("/proc/self/smaps_rollup", budget)
    rss = next((int(p.split()[1]) for p in (roll or "").splitlines() if p.startswith("Rss:") and p.split()[1:2]
                and p.split()[1].isdigit()), "missing")
    return cpu_s, rss


def parse_cpu_max(text, status):
    """cpu.max literal kept under a fixed grammar (max or bounded numeric
    tokens only); quota ('max' or positive int) and period parsed;
    malformed is distinct from missing."""
    if text is None:
        return {"state": "missing", "literal": "missing",
                "quota": "missing", "period": "missing"}
    literal = " ".join(text.split())

    def keep(lit):
        toks = lit.split()
        ok = bool(toks) and len(lit) <= 40 and all(
            t == "max" or (t.isdigit() and 0 < int(t) <= 10**12) for t in toks)
        return lit if ok else "invalid"

    if status != "ok":
        return {"state": status, "literal": keep(literal),
                "quota": "missing", "period": "missing"}
    toks = literal.split()
    if len(toks) == 2 and toks[1].isdigit() and 0 < int(toks[1]) <= 10**12:
        if toks[0] == "max":
            return {"state": "ok", "literal": literal, "quota": "max",
                    "period": int(toks[1])}
        if toks[0].isdigit() and 0 < int(toks[0]) <= 10**12:
            return {"state": "ok", "literal": literal, "quota": int(toks[0]),
                    "period": int(toks[1])}
    return {"state": "malformed", "literal": keep(literal),
            "quota": "missing", "period": "missing"}


def self_no_udp(budget):
    """Self UDP proof by FULL /proc/self/fd enumeration: scandir keeps the
    dirfd open for the whole iteration (stable listing; its own fd entry
    readlinks to /proc/self/fd and is skipped, no transient race). Every
    fd counts against the caller budget and both caps; over-cap ->
    truncated, unreadable -> unknown, never a guess. Socket fds absent
    from the own UDP tables are not UDP (TCP/unix): no intersection is a
    legitimate none."""
    socks, seen = [], 0
    try:
        with os.scandir("/proc/self/fd") as it:
            for entry in it:
                seen += 1
                budget[1] += 1
                if seen > SELF_FD_PROBE or budget[1] > FD_CAP:
                    return {"udpSockets": "unknown", "status": "truncated"}
                if not entry.name.isdigit():
                    return {"udpSockets": "unknown", "status": "unknown"}
                try:
                    target = os.readlink(f"/proc/self/fd/{entry.name}")
                except OSError:
                    return {"udpSockets": "unknown", "status": "unknown"}
                if target == "/proc/self/fd":
                    continue
                if target.startswith("socket:["):
                    inner = target[8:-1]
                    if not inner.isdigit():
                        return {"udpSockets": "unknown", "status": "unknown"}
                    socks.append(int(inner))
    except OSError:
        return {"udpSockets": "unknown", "status": "unknown"}
    if not socks:
        return {"udpSockets": "none", "status": "ok"}
    inodes = set()
    for proto in ("udp", "udp6"):
        text, status = read(f"/proc/self/net/{proto}", budget)
        if text is None or status != "ok":
            return {"udpSockets": "unknown", "status": "unknown"}
        for line in text.splitlines()[1:]:
            parts = line.split()
            if len(parts) > 9 and parts[9].isdigit():
                inodes.add(int(parts[9]))
    if inodes & set(socks):
        return {"udpSockets": "present", "status": "incomplete"}
    return {"udpSockets": "none", "status": "ok"}


def self_no_children(budget):
    """The observer never spawns children: enumerate own thread dirs with
    iter_dir (dirfd held open, stable listing), count entries against
    the caller budget. Truncation, empty list or unreadable children
    file reject to unknown; none is never assumed."""
    tasks, truncated = iter_dir("/proc/self/task", 8)
    budget[1] += len(tasks)
    if truncated or not tasks or budget[1] > FD_CAP:
        return "unknown"
    found = False
    for task in tasks:
        kids, status = read(f"/proc/self/task/{task}/children", budget)
        if kids is None or status != "ok":
            return "unknown"
        if numbers(kids):
            found = True
    return "present" if found else "none"

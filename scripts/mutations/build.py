"""Build disposable mutation binaries from one immutable commit."""
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tarfile

import source_cases
import pool_cases
from targets import ALTERNATE, CONTAINED, RUST, TARGETS, ring_cases, ts_cases

ROOT = Path(__file__).resolve().parents[2]

# This helper exists only inside the disposable checkout. Diagnostic tests
# sometimes capture stderr in a child, so use an inherited, per-run sidecar.
HELPER = r"""
fn mutation_probe(id: u32, value: bool) -> bool {
    use std::io::Write;
    static CASE: std::sync::LazyLock<(u32,bool)> = std::sync::LazyLock::new(|| {
        (std::env::var("WT_PROBE_ID").unwrap_or_default().parse().unwrap_or(0),
         std::env::var("WT_PROBE_INVERT").as_deref() == Ok("1"))
    });
    if id != CASE.0 { return value; }
    // A contained inversion can execute only on its named unit test thread.
    match id {
        // CONTAINED_CASES
        _ => {}
    }
    static TRACE: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    TRACE[value as usize].call_once(|| {
        let path = std::env::var_os("WT_PROBE_TRACE").expect("missing probe trace");
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(file, "{} {} {}", id, CASE.1, value).unwrap();
    });
    value ^ CASE.1
}
"""


def stop_and_reap(process):
    """Report unconfirmed tree shutdown even when the direct child is reaped."""
    tree_error = None
    try:
        if sys.platform == "win32":
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(process.pid)],
                           timeout=15, check=True)
        else:
            os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass  # The group may already have exited between timeout and kill.
    except (OSError, subprocess.SubprocessError) as exc:
        tree_error = exc
    try:
        process.kill()
    except ProcessLookupError:
        pass
    except OSError as exc:
        tree_error = tree_error or exc
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired as exc:
        raise RuntimeError(f"could not reap mutation process {process.pid} after kill") from exc
    if tree_error is not None:
        raise RuntimeError(f"mutation process {process.pid}: tree cleanup unconfirmed") from tree_error


def run(command, cwd, env, log, timeout, *, diagnostics=None):
    errors = diagnostics.open("wb") if diagnostics else nullcontext(subprocess.STDOUT)
    with errors as stderr, log.open("wb") as stream:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stream,
                                   stderr=stderr, start_new_session=sys.platform != "win32")
        try:
            return process.wait(timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
            stop_and_reap(process)
            if isinstance(exc, KeyboardInterrupt):
                raise
            return None


def snapshot(work, revision, javascript=False):
    archive = work.parent / "source.tar"
    with archive.open("wb") as out:
        subprocess.run(["git", "archive", revision], cwd=ROOT, stdout=out,
                       check=True, timeout=90)
    with tarfile.open(archive) as source:
        source.extractall(work, filter="data")
    if javascript:
        (work / "node_modules").symlink_to(ROOT / "node_modules", target_is_directory=True)


def instrument(work, ids):
    if set(ids) & ts_cases.TARGETS.keys():
        ts_cases.instrument(work, [n for n in ids if n in ts_cases.TARGETS])
    ids = [n for n in ids if n not in ts_cases.TARGETS]
    source_cases.prepare(work, ids)
    pool_cases.prepare(work, ids)
    if set(ids) & ring_cases.TARGETS.keys():
        ring_cases.prepare(work, ids)
    guards = "\n".join(
        f'{n} if !cfg!(test) || std::thread::current().name() != Some("{RUST[n][0]}") => return value,'
        for n in ids if n in CONTAINED
    )
    crates = set()
    # Apply the suppression guard before the alternate action at the same site.
    for number in sorted(ids):
        path, context, expression = TARGETS[number]
        file = work / path
        crates.add(work.joinpath(*Path(path).parts[:2]))
        if number in source_cases.TARGETS or number in pool_cases.TARGETS:
            continue
        text = file.read_text()
        if number in (1702, 1703):
            if text.count(expression) != 1:
                raise ValueError(f"{number}: ambiguous or missing panic action")
            old, new = ("abort_session", "reap_session") if number == 1702 else ("reap_session", "abort_session")
            alternate = expression.replace(old, new)
            branch = f"if crate::mutation_probe({number}, false) {{ {alternate} }} else {{ {expression} }}"
            file.write_text(text.replace(expression, branch))
            continue
        if number in (1506, 1601, 1602):
            # Suppress one callback or panic action only for the selected probe.
            anchor = expression
            if text.count(anchor) != 1:
                raise ValueError("ambiguous or missing action")
            file.write_text(text.replace(anchor, f"if crate::mutation_probe({number}, true) {{ {anchor} }}"))
            continue
        # A change in surrounding control flow invalidates the 678 proof.
        if number == 678 and hashlib.sha256(text.encode()).hexdigest() != (
            "d9820a0863fc7c0cde0324b0e1ccccba94604d723b77c962e7f6a0df5396f005"
        ):
            raise ValueError("review the incomplete session ID equivalence proof")
        anchor = context or expression
        if text.count(anchor) != 1 or anchor.count(expression) != 1:
            raise ValueError(f"{number}: ambiguous or missing target in {path}")
        if number in ALTERNATE:
            probe = (f"(if crate::mutation_probe({number}, false) {{ {ALTERNATE[number]} }} "
                     f"else {{ {expression} }})")
        else:
            probe = f"crate::mutation_probe({number}, {expression})"
        replacement = anchor.replace(expression, probe)
        file.write_text(text.replace(anchor, replacement))
    for crate in crates:
        with (crate / "src/lib.rs").open("a") as out:
            out.write(HELPER.replace("// CONTAINED_CASES", guards))


def crate_of(kind):
    return "native" if kind == "addon" else kind


def compile_command(kind, platform):
    crate = crate_of(kind)
    # Rust 1.95's automatic debuginfo stripping can misalign Mach-O LINKEDIT
    # on macOS 27. Keep the final disposable addon unstripped. Dependencies,
    # release builds, signing, and loader validation retain their normal policy.
    darwin_addon = kind == "addon" and platform == "darwin"
    cmd = ["cargo", "rustc" if darwin_addon else "build" if kind == "addon" else "test", "--lib",
           "--locked", "--manifest-path", f"crates/{crate}/Cargo.toml",
           "--message-format=json"]
    if kind != "addon":
        cmd.append("--no-run")
    if darwin_addon:
        cmd.extend(["--", "-C", "strip=none"])
    return cmd


def compile_target(work, kind, output, env):
    crate = crate_of(kind)
    cmd = compile_command(kind, sys.platform)
    log = output / f"{kind}-build.log"
    if run(cmd, work, env, log, 1200) != 0:
        raise RuntimeError(f"build failed or timed out, see {log}")
    for line in log.read_text(errors="replace").splitlines():
        if not line.startswith("{"):
            continue
        row = json.loads(line)
        if row.get("reason") != "compiler-artifact":
            continue
        if Path(row["target"]["src_path"]).resolve() != work / f"crates/{crate}/src/lib.rs":
            continue
        if kind == "addon":
            for name in row["filenames"]:
                if name.endswith((".so", ".dylib")):
                    return shutil.copy2(name, work / "probe.node")
        elif row.get("executable"):
            suffix = ".exe" if sys.platform == "win32" else ""
            return shutil.copy2(row["executable"], work / f"{crate}-test{suffix}")
    raise RuntimeError(f"missing {kind} binary, see {log}")


def environment():
    if sys.platform not in ("darwin", "linux", "win32"):
        raise RuntimeError("The mutation runner requires Linux, macOS or Windows")
    env = os.environ.copy()
    for key in list(env):
        if key.startswith(("WEBTRANSPORT_", "WT_PROBE_")):
            del env[key]
    env.update(CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_INCREMENTAL="0", NO_COLOR="1")
    return env

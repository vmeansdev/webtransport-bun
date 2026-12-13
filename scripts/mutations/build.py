"""Build disposable mutation binaries from one immutable commit."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tarfile

from targets import TARGETS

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
    static TRACE: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    TRACE[value as usize].call_once(|| {
        let path = std::env::var_os("WT_PROBE_TRACE").expect("missing probe trace");
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(file, "{} {} {}", id, CASE.1, value).unwrap();
    });
    value ^ CASE.1
}
"""


def run(command, cwd, env, log, timeout):
    with log.open("wb") as stream:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stream,
                                   stderr=subprocess.STDOUT, start_new_session=True)
        try:
            return process.wait(timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            if isinstance(exc, KeyboardInterrupt):
                raise
            return None


def snapshot(work, revision):
    archive = work.parent / "source.tar"
    with archive.open("wb") as out:
        subprocess.run(["git", "archive", revision], cwd=ROOT, stdout=out,
                       check=True, timeout=90)
    with tarfile.open(archive) as source:
        source.extractall(work, filter="data")
    (work / "node_modules").symlink_to(ROOT / "node_modules", target_is_directory=True)


def instrument(work, ids):
    crates = set()
    for number in ids:
        path, context, expression = TARGETS[number]
        file = work / path
        crates.add(work.joinpath(*Path(path).parts[:2]))
        text = file.read_text()
        # A change in surrounding control flow invalidates the 678 proof.
        if number == 678 and hashlib.sha256(text.encode()).hexdigest() != (
            "f14bef5c7d00bfb3deeeb116f211ebe590b079490ada568819cfa0a98f51d07d"
        ):
            raise ValueError("review the incomplete session ID equivalence proof")
        anchor = context or expression
        if text.count(anchor) != 1 or anchor.count(expression) != 1:
            raise ValueError(f"{number}: ambiguous or missing target in {path}")
        replacement = anchor.replace(expression, f"crate::mutation_probe({number}, {expression})")
        file.write_text(text.replace(anchor, replacement))
    for crate in crates:
        with (crate / "src/lib.rs").open("a") as out:
            out.write(HELPER)


def compile_target(work, kind, output, env):
    wasm = kind == "wasm"
    crate = "wasm" if wasm else "native"
    cmd = ["cargo", "build" if kind == "addon" else "test", "--lib",
           "--locked", "--manifest-path", f"crates/{crate}/Cargo.toml",
           "--message-format=json"]
    if kind != "addon":
        cmd.append("--no-run")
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
            return shutil.copy2(row["executable"], work / f"{crate}-test")
    raise RuntimeError(f"missing {kind} binary, see {log}")


def environment():
    if sys.platform not in ("darwin", "linux"):
        raise RuntimeError("The mutation runner requires Linux or macOS")
    env = os.environ.copy()
    for key in list(env):
        if key.startswith(("WEBTRANSPORT_", "WT_PROBE_")):
            del env[key]
    env.update(CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_INCREMENTAL="0", NO_COLOR="1")
    return env

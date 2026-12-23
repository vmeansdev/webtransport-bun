"""One exact source edit at a time in the archived candidate. Never edit a live checkout."""
import hashlib
import json
from pathlib import Path
import re
import sys

from rust_tests import rust_test_kind

CASES = {int(k): v for k, v in json.loads(Path(__file__).with_suffix(".json").read_text()).items()}
RUST_PACKAGES = {"core": "webtransport-core", "native": "native"}
PHASES = ("original", "inverted", "restored")


def evaluate(code, output, pattern, message, rust, shell=False, diagnostics=""):
    # Rust identity and outcome come from stdout only. Product code may write
    # to stderr in the middle of a libtest result line.
    evidence = output + "\n" + diagnostics
    if code is None or re.search(r"this test timed out after|test timed out after", evidence):
        return "timeout"
    if code < 0 or "panic in a destructor during cleanup" in evidence:
        return "abort"
    if shell:
        if code == 0:
            return "pass"
        return "detected" if code == 1 and output.strip() == message else "wrong-failure"
    if rust:
        def reported(result):
            return any(f"test {pattern}{kind} ... {result}" in output for kind in ("", " - should panic"))
        if reported("ok") and "test result: ok. 1 passed;" in output and code == 0:
            return "pass"
        failed = (code == 101 and reported("FAILED")
                  and "test result: FAILED. 0 passed; 1 failed;" in output)
    else:
        matches = re.findall(r"^\((pass|fail)\) (.*)$", output, re.M)
        if not matches or any(not re.search(pattern, label) for _, label in matches):
            return "test-missing"
        if code == 0 and all(status == "pass" for status, _ in matches) and " 0 fail" in output:
            return "pass"
        failed = code == 1 and any(status == "fail" for status, _ in matches)
    # Bun prints adjacent source (including comments) before the diagnostic.
    # Only the emitted failure, never a source line or test title, can kill.
    # A should_panic test that returns reports libtest's note, not a panic.
    diagnostic = []
    for stream in (output, diagnostics) if rust else (output,):
        active = False
        for line in stream.splitlines():
            if re.match(r"^\s*\d+ \||^\((?:pass|fail|skip)\)|^\s+at ", line):
                active = False
            elif (rust and (" panicked at " in line or line.startswith("note: test did not panic as expected"))
                  or (not rust and re.match(r"^(?:error|\w*Error|E_[A-Z_]+):", line))):
                active = True
            if active:
                diagnostic.append(line)
    return "detected" if failed and message in "\n".join(diagnostic) else "wrong-failure"


def invert_source(number, original, before, after):
    """Apply the exact edit and any ownership changes required by this probe."""
    source = original.replace(before, after)
    if number == 5564:
        # Keep a strong sender only for the lifetime of the retained session
        # logger. A leaked sender would prevent callback release and hide the
        # intended post-session delivery failure behind a timeout.
        edits = (
            ("tx: self.tx.downgrade(),\n            debug: self.debug,\n            target: self.debug.then",
             "tx: self.tx.downgrade(),\n            _keepalive: None,\n            debug: self.debug,\n            target: self.debug.then"),
            ("tx: self.tx.downgrade(),\n            debug: self.debug,\n            target: None,",
             "tx: self.tx.downgrade(),\n            _keepalive: Some(self.tx.clone()),\n            debug: self.debug,\n            target: None,"),
        )
        for old, new in edits:
            if source.count(old) != 1:
                raise ValueError(f"{number}: missing or ambiguous ownership edit")
            source = source.replace(old, new)
    return source


def probe(number, work, output, revision, env, run):
    path, before, after, suite, pattern, message = CASES[number]
    file = work / path
    original = file.read_text()
    if original.count(before) != 1 or before == after:
        raise ValueError(f"{number}: missing or ambiguous mutation")
    rust = path.endswith(".rs")
    command = (["cargo", "test", "--locked", "-p", *([RUST_PACKAGES[rust_test_kind(pattern)], "--lib"] if suite == "native" else ["adversary", "--bin", "adversary"] if suite == "adversary" else ["reference", "--lib"] if suite == "reference" else ["reference", "--bin", suite]), "--", pattern, "--exact"]
               if rust else ["bun", "test", "./" + suite, "-t", pattern])
    if suite in ("early-data", "wtransport-lib", "wtransport-drain", "wtransport-qpack", "wtransport-refuse"):
        target = {"early-data": ["--test", "zero_rtt"], "wtransport-lib": ["--lib"],
                  "wtransport-qpack": ["--test", "qpack_dynamic"],
                  "wtransport-refuse": ["--test", "session_refuse"],
                  "wtransport-drain": ["--test", "session_drain"]}[suite]
        command = ["cargo", "test", "--locked", "--manifest-path", "vendor/wtransport-fork/Cargo.toml",
                   "-p", "wtransport", "--features", "dangerous-configuration,self-signed,quinn",
                   *target, "--", pattern, "--exact"]
    if suite == "wtransport-proto":
        command = ["cargo", "test", "--locked", "--manifest-path", "vendor/wtransport-fork/Cargo.toml",
                   "-p", "wtransport-proto", "--features", "async", "--lib", "--", pattern, "--exact"]
    if suite == "quinn-proto":
        command = ["cargo", "test", "--locked", "--manifest-path", "vendor/quinn-proto-fork/Cargo.toml",
                   "--lib", "--", pattern, "--exact"]
    if suite == "wasm":
        command = ["cargo", "test", "--locked", "--manifest-path", "crates/wasm/Cargo.toml",
                   "--features", "dev-insecure", "--lib", "--", pattern, "--exact"]
    python = suite == "scripts/mutations/aggregate_checks.py"
    if python:
        command = ["python3", "-B", "-m", "unittest", pattern]
        env = dict(env, PYTHONPATH=str(work / "scripts/mutations"))
    shell = suite.endswith(".test.sh") or suite == "scripts/test-codeql-transfer.sh"
    if shell:
        command = ["bash", suite]
    phases, codes, hashes = {}, {}, {}
    try:
        for phase in PHASES:
            source = invert_source(number, original, before, after) if phase == "inverted" else original
            file.write_text(source)
            hashes[phase] = hashlib.sha256(file.read_bytes()).hexdigest()
            log = output / f"{number}-{phase}.log"
            errors = log.with_suffix(".stderr.log") if rust else None
            code = run(command, work, env, log, 180 if rust else 35, diagnostics=errors)
            codes[phase] = code
            text = log.read_text(errors="replace")
            if python:
                name = pattern.rsplit(".", 1)[-1]
                if code == 0 and "Ran 1 test" in text and "\nOK" in text:
                    phases[phase] = "pass"
                elif (code == 1 and f"FAIL: {name} " in text and "FAILED (failures=1)" in text
                      and message in text.split("Traceback", 1)[-1]):
                    phases[phase] = "detected"
                else:
                    phases[phase] = "wrong-failure"
            else:
                phases[phase] = evaluate(code, text, pattern, message, rust, shell,
                                         errors.read_text(errors="replace") if errors else "")
            if file.read_text() != source:
                raise RuntimeError(f"{number}: source changed under test")
    finally:
        file.write_text(original)
    result = phases["inverted"]
    if phases["original"] != "pass" or phases["restored"] != "pass":
        result = "invalid-control"
    native_identity = {}
    if 5523 <= number <= 5544:
        binary = Path(env["WEBTRANSPORT_NATIVE_ADDON_PATH"])
        native_identity = {"native_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                           "native_revision": revision}
    return dict(**native_identity, revision=revision, host=sys.platform, id=number, structural=False, contained=False,
                test=pattern, target=path, phases=phases, exits=codes, hashes=hashes, diagnostic=message,
                disposition={"detected": "killed", "pass": "survived"}.get(result, result))

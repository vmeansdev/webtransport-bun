#!/usr/bin/env python3
"""Guard the coverage lane against stale or redirected cargo target dirs.

The coverage job cached the whole crates/wasm/target tree. A restored
instrumented tree from an older compiler is one hypothesis for the 34
standalone WASM coverage floor misses (not 34 modules) seen despite 547
passing tests on coverage.yml, while the release coverage job on the same
source passed. This guard runs after cache restore and before any coverage
command. It refuses present (even empty) CARGO_LLVM_COV_TARGET_DIR or
CARGO_TARGET_DIR variables, symlinked or redirected cargo target
directories and any preexisting llvm-cov-target, even dangling. It never
deletes or mutates anything: a refusal keeps the exact restored bytes
available for inspection.
"""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

REDIRECT_VARS = ("CARGO_LLVM_COV_TARGET_DIR", "CARGO_TARGET_DIR")
GUARD_ERROR = "coverage target guard:"
METADATA_TIMEOUT_SECONDS = 120


def manifests_for(root: Path):
    return [
        (root / "Cargo.toml", root / "target"),
        (
            root / "crates" / "wasm" / "Cargo.toml",
            root / "crates" / "wasm" / "target",
        ),
    ]


def check(root: Path, env, locked: bool) -> list:
    errors = []
    for var in REDIRECT_VARS:
        if var in env:
            errors.append(
                f"{GUARD_ERROR} {var} must not be present on the coverage lane "
                f"(found set to {env[var]!r}, empty included)"
            )
    for manifest, expected in manifests_for(root):
        if not manifest.is_file():
            errors.append(f"{GUARD_ERROR} missing manifest: {manifest}")
            continue
        node = expected
        while node != root and node.parent != node:
            if node.is_symlink():
                errors.append(f"{GUARD_ERROR} symlinked cargo target path: {node}")
                break
            node = node.parent
        if os.path.lexists(str(expected / "llvm-cov-target")):
            errors.append(
                f"{GUARD_ERROR} preexisting llvm-cov-target under {expected} "
                "(stale instrumented cache; refusing to reuse or delete it)"
            )
        cmd = [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
            str(manifest),
        ]
        if locked:
            cmd.append("--locked")
        try:
            done = subprocess.run(
                cmd,
                capture_output=True,
                text=True,
                cwd=str(root),
                timeout=METADATA_TIMEOUT_SECONDS,
            )
        except OSError as exc:
            errors.append(f"{GUARD_ERROR} cargo metadata could not start for {manifest}: {exc}")
            continue
        except subprocess.TimeoutExpired:
            errors.append(
                f"{GUARD_ERROR} cargo metadata timed out after "
                f"{METADATA_TIMEOUT_SECONDS}s for {manifest}"
            )
            continue
        if done.returncode != 0:
            tail = done.stderr.strip().splitlines()
            errors.append(
                f"{GUARD_ERROR} cargo metadata failed for {manifest}: {tail[-1] if tail else 'no stderr'}"
            )
            continue
        actual = Path(json.loads(done.stdout)["target_directory"])
        if actual != expected:
            errors.append(
                f"{GUARD_ERROR} {manifest}: target_directory {actual} != expected {expected}"
            )
    return errors


def _scaffold(root: Path) -> None:
    (root / "src").mkdir()
    (root / "Cargo.toml").write_text(
        '[package]\nname = "guard-selftest"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n'
    )
    (root / "src" / "lib.rs").write_text("")
    wasm = root / "crates" / "wasm"
    wasm.mkdir(parents=True)
    (wasm / "Cargo.toml").write_text(
        '[package]\nname = "guard-selftest-wasm"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n'
    )
    (wasm / "src").mkdir()
    (wasm / "src" / "lib.rs").write_text("")


def self_test() -> int:
    failures = []

    def expect_scenario(name: str, errors: list, must_contain) -> None:
        if must_contain is None:
            if errors:
                failures.append(f"{name}: expected clean pass, got {errors}")
            return
        joined = "\n".join(errors)
        if not errors or not all(needle in joined for needle in must_contain):
            failures.append(f"{name}: expected {must_contain!r} in {errors}")

    with tempfile.TemporaryDirectory(prefix="coverage-target-guard-") as tmp:
        root = Path(tmp).resolve()
        _scaffold(root)
        expect_scenario("clean", check(root, {}, locked=False), None)

        stale = root / "target" / "llvm-cov-target"
        stale.mkdir(parents=True)
        expect_scenario(
            "contaminated llvm-cov-target dir",
            check(root, {}, locked=False),
            ["preexisting llvm-cov-target"],
        )
        stale.rmdir()
        stale.symlink_to(root / "does-not-exist")
        expect_scenario(
            "dangling llvm-cov-target symlink",
            check(root, {}, locked=False),
            ["preexisting llvm-cov-target"],
        )
        stale.unlink()

        (root / "target").rename(root / "target-real")
        (root / "target").symlink_to(root / "target-real")
        expect_scenario(
            "symlinked target dir",
            check(root, {}, locked=False),
            ["symlinked cargo target path"],
        )
        (root / "target").unlink()
        (root / "target-real").rename(root / "target")

        expect_scenario(
            "CARGO_TARGET_DIR redirect",
            check(root, {"CARGO_TARGET_DIR": str(root / "elsewhere")}, locked=False),
            ["CARGO_TARGET_DIR must not be present"],
        )
        expect_scenario(
            "CARGO_LLVM_COV_TARGET_DIR redirect",
            check(
                root,
                {"CARGO_LLVM_COV_TARGET_DIR": str(root / "instrumented")},
                locked=False,
            ),
            ["CARGO_LLVM_COV_TARGET_DIR must not be present"],
        )

    if failures:
        for failure in failures:
            print(f"coverage-target-guard self-test: {failure}", file=sys.stderr)
        return 1
    print("coverage-target-guard self-test: ok (clean/contaminated/redirected incl. symlinks)")
    return 0


def main() -> int:
    if "--self-test" in sys.argv[1:]:
        return self_test()
    errors = check(Path.cwd().resolve(), os.environ, locked=True)
    if errors:
        for error in errors:
            print(error, file=sys.stderr)
        return 1
    print("coverage target guard: ok (uninstrumented target dirs only)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

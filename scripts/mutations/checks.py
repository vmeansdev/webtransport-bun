"""Small classification controls run before building any mutation binaries."""
import os
from pathlib import Path
import shutil
import sys
import subprocess
from unittest.mock import Mock, patch
import tempfile
import unittest

from build import ROOT, compile_command, compile_target, instrument, run
from run import disposition, evaluate

# Every file an instrumented probe or its inspector can touch lives here.
PROBE_SOURCES = ("crates/core/src", "crates/native/src", "crates/wasm/src", "packages/webtransport/src",
                 "scripts/test-attempt.ts")


def instrumented_groups():
    """The (host, group, ids) batches run.py hands to build.instrument."""
    from aggregate import supported_ids
    from harness import CASES
    from run import kind
    for host in ("linux", "darwin", "win32"):
        supported = supported_ids(host)
        for group in ("native", "wasm", "addon", "rust-pool"):
            ids = [n for n in sorted(supported) if n not in CASES and kind(n) == group]
            if ids:
                yield host, group, ids


def copy_probe_sources(source, work):
    for name in PROBE_SOURCES:
        (work / name).parent.mkdir(parents=True, exist_ok=True)
        if (source / name).is_dir():
            shutil.copytree(source / name, work / name)
        else:
            shutil.copy2(source / name, work / name)


def anchor_failures(source):
    """Instrument each batch in a copy of source and check every exact edit."""
    from harness import CASES
    failures = []
    for host, group, ids in instrumented_groups():
        with tempfile.TemporaryDirectory(prefix="wt-anchors-") as tmp:
            work = Path(tmp)
            copy_probe_sources(source, work)
            try:
                instrument(work, ids)
            except (ValueError, AssertionError) as exc:
                failures.append(f"{host} {group}: {exc or type(exc).__name__}")
    texts = {}
    for number, (path, before, after, *_) in sorted(CASES.items()):
        if path not in texts:
            file = source / path
            texts[path] = file.read_text() if file.is_file() else None
        text = texts[path]
        if text is None or text.count(before) != 1 or before == after:
            found = "missing file" if text is None else f"{text.count(before)} matches"
            failures.append(f"harness {number}: {found} in {path}")
    return failures


class RunnerChecks(unittest.TestCase):
    def test_every_probe_anchor_matches_exactly_once_at_head(self):
        from aggregate import REQUIRED
        from harness import CASES
        covered = [n for _, _, ids in instrumented_groups() for n in ids]
        self.assertEqual(set(covered) | CASES.keys(), REQUIRED)
        self.assertEqual(anchor_failures(ROOT), [])

    def test_alternatives_replace_expressions_and_not_statements(self):
        """`(if probe { other } else { this; })` is no statement of its own."""
        from build import ALTERNATE, TARGETS
        for number, other in ALTERNATE.items():
            for text in (TARGETS[number][2], other):
                self.assertFalse(not text.strip() or text.rstrip().endswith(";"), number)

    def test_anchor_gate_refuses_missing_and_duplicated_anchors(self):
        from harness import CASES
        from targets import TARGETS
        harness_id = min(n for n, case in CASES.items() if case[0].startswith("crates/core/src/"))
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp)
            copy_probe_sources(ROOT, source)
            # A rewritten decision drops the 368 context; a copied line doubles 491.
            path, context, _ = TARGETS[368]
            file = source / path
            file.write_text(file.read_text().replace(context, "if early_data.allows_early() {"))
            path, _, expression = TARGETS[491]
            file = source / path
            file.write_text(file.read_text() + f"\n// {expression}\n")
            path, before = CASES[harness_id][:2]
            file = source / path
            file.write_text(file.read_text().replace(before, before + before, 1))
            failures = anchor_failures(source)
        self.assertTrue(any("addon" in f and "368: ambiguous or missing target" in f for f in failures), failures)
        self.assertTrue(any("native" in f and "491: ambiguous or missing target" in f for f in failures), failures)
        self.assertIn(f"harness {harness_id}: 2 matches in {CASES[harness_id][0]}", failures)

    def test_build_commands_and_environment_are_scoped(self):
        for platform in ("darwin", "linux", "win32"):
            for kind in ("addon", "core", "native", "wasm"):
                with self.subTest(platform=platform, kind=kind):
                    crate = "native" if kind == "addon" else kind
                    operation = ("rustc" if platform == "darwin" else "build") if kind == "addon" else "test"
                    expected = ["cargo", operation, "--lib", "--locked", "--manifest-path",
                                f"crates/{crate}/Cargo.toml", "--message-format=json"]
                    if kind != "addon":
                        expected.append("--no-run")
                    elif platform == "darwin":
                        expected.extend(["--", "-C", "strip=none"])
                    self.assertEqual(compile_command(kind, platform), expected)
                    env = {"CARGO_PROFILE_DEV_DEBUG": "0", "RUSTFLAGS": "unchanged"}
                    original = env.copy()
                    with tempfile.TemporaryDirectory() as tmp, patch("build.sys.platform", platform), \
                            patch("build.run", return_value=1) as execute:
                        work = Path(tmp)
                        with self.assertRaisesRegex(RuntimeError, "build failed"):
                            compile_target(work, kind, work, env)
                        execute.assert_called_once_with(expected, work, env, work / f"{kind}-build.log", 1200)
                    self.assertEqual(env, original)

    def test_native_stream_probes_that_require_the_wasm_fixture(self):
        from harness import CASES
        from run import kind, needs_both_engines

        for number in [2342, 2343, 2344, 2358, 2359, 2360, 2361, 2362, 2441, 2442, 2443, 2444, 2445]:
            self.assertTrue(needs_both_engines(CASES[number][3]))
            self.assertEqual(kind(number), "wasm-fixtures")
        self.assertFalse(needs_both_engines("test/native/streams/ordinary.test.ts"))

    def test_only_a_traced_failure_at_the_intended_assertion_counts(self):
        text = "test probe ... FAILED\ntest result: FAILED. 0 passed; 1 failed;"
        def classify(code=101, trace="150 true true", name="probe", fragment="intended"):
            return evaluate(code, text + "\nintended", trace, 150, name, True, [fragment])

        self.assertEqual(classify(), "detected")
        self.assertEqual(classify(None), "timeout")
        self.assertEqual(classify(-6), "abort")
        self.assertEqual(classify(trace=""), "activation-missing")
        self.assertEqual(classify(trace="150 false true"), "activation-missing")
        self.assertEqual(classify(trace="142 true true"), "activation-missing")
        self.assertEqual(classify(name="other"), "test-missing")
        self.assertEqual(classify(fragment="different"), "wrong-failure")

    def test_harness_source_frame_is_not_a_diagnostic(self):
        from harness import evaluate as check
        text = "3 | // intended\nerror: unrelated\n(fail) selected\n 1 fail"
        self.assertEqual(check(1, text, "selected", "intended", False), "wrong-failure")
        self.assertEqual(check(1, text, "selected", "unrelated", False), "detected")
        self.assertEqual(check(None, text, "selected", "unrelated", False), "timeout")

    def test_rust_harness_reads_outcome_from_stdout_and_diagnostics_from_either_stream(self):
        from harness import evaluate as check
        ok = "test probe ... ok\ntest result: ok. 1 passed; 0 failed;\n"
        fail = ("test probe ... FAILED\n---- probe stdout ----\n"
                "thread 'probe' panicked at src/lib.rs:1:1:\nintended\n"
                "test result: FAILED. 0 passed; 1 failed;\n")
        noise = "webtransport-native: session closed event dropped\n"
        self.assertEqual(check(0, ok, "probe", "intended", True, diagnostics=noise), "pass")
        self.assertEqual(check(101, fail, "probe", "intended", True, diagnostics=noise), "detected")
        # Stderr can neither supply the result nor a diagnostic outside a panic.
        self.assertEqual(check(0, "", "probe", "intended", True, diagnostics=ok), "wrong-failure")
        self.assertEqual(check(101, fail.replace("intended", "other"), "probe", "intended", True,
                               diagnostics="intended\n"), "wrong-failure")
        worker = "thread 'worker' panicked at src/lib.rs:2:2:\nintended\n"
        self.assertEqual(check(101, fail.replace("intended", "other"), "probe", "intended", True,
                               diagnostics=worker), "detected")
        self.assertEqual(check(101, fail, "probe", "intended", True,
                               diagnostics="test timed out after 60s"), "timeout")

    def test_rust_harness_accepts_a_should_panic_test_that_returned(self):
        from harness import evaluate as check
        ok = "test probe - should panic ... ok\ntest result: ok. 1 passed; 0 failed;\n"
        fail = ("test probe - should panic ... FAILED\n---- probe stdout ----\n"
                "note: test did not panic as expected at src/lib.rs:1:1\n"
                "test result: FAILED. 0 passed; 1 failed;\n")
        self.assertEqual(check(0, ok, "probe", "test did not panic as expected", True), "pass")
        self.assertEqual(check(101, fail, "probe", "test did not panic as expected", True), "detected")
        self.assertEqual(check(101, fail.replace("note: test", "test"), "probe",
                               "test did not panic as expected", True), "wrong-failure")

    def test_both_controls_must_pass(self):
        self.assertEqual(disposition(150, ["pass", "detected", "pass"]), "killed")
        self.assertEqual(disposition(150, ["pass"] * 3), "survived")
        self.assertEqual(disposition(150, ["pass", "timeout", "pass"]), "timeout")
        self.assertEqual(disposition(150, ["abort", "detected", "pass"]), "invalid-control")
        self.assertEqual(disposition(150, ["pass", "detected", "abort"]), "invalid-control")

    def test_equivalence_requires_both_fin_states(self):
        text = "test probe ... ok\ntest result: ok. 1 passed; 0 failed;"
        one = "678 true false"
        self.assertEqual(evaluate(0, text, one, 678, "probe", True, []), "activation-missing")
        self.assertEqual(evaluate(0, text, "678 true true", 678, "probe", True, []), "activation-missing")
        both = one + "\n678 true true"
        self.assertEqual(evaluate(0, text, both, 678, "probe", True, []), "pass")
        self.assertEqual(disposition(678, ["pass"] * 3), "equivalent")
        self.assertEqual(disposition(678, ["pass", "detected", "pass"]), "unexpected-change")

    def test_worker_diagnostics_cannot_corrupt_or_supply_rust_results(self):
        # Force the exact interleaving observed in probe 1601 without relying on timing.
        program = """
import os
os.write(1, b'test probe ... FAILED\\ntest result: FAILED')
os.write(2, b'worker is shutting down\\nintended assertion\\n')
os.write(1, b'. 0 passed; 1 failed;\\n')
raise SystemExit(101)
"""
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "probe.log"
            err = out.with_suffix(".stderr.log")
            code = run([sys.executable, "-c", program], tmp, os.environ.copy(),
                       out, 10, diagnostics=err)
            stdout, stderr = out.read_text(), err.read_text()
        self.assertEqual(code, 101)
        self.assertNotIn("worker", stdout)
        self.assertIn("worker", stderr)

        def classify(report, diagnostics):
            return evaluate(code, report, "1601 true true", 1601, "probe", True,
                            ["intended assertion"], diagnostics)

        self.assertEqual(classify(stdout, stderr), "detected")
        self.assertEqual(classify("", stdout + stderr), "test-missing")
        self.assertEqual(classify("test probe ... FAILED", stdout + stderr), "unexpected-exit")
        self.assertEqual(classify(stdout, ""), "wrong-failure")
        self.assertEqual(classify(stdout, stderr + "panic in a destructor during cleanup"), "abort")
        self.assertEqual(classify(stdout, stderr + "test timed out after"), "timeout")
        self.assertEqual(classify(stdout.replace("... FAILED", "... ok"), stderr), "unexpected-exit")
        self.assertEqual(classify(stdout + "test result: ok. 1 passed; 0 failed;", stderr), "unexpected-exit")

    def test_allocator_child_and_parent_reports_must_agree(self):
        ok = "test probe ... ok\ntest result: ok. 1 passed; 0 failed;\n"
        fail = "test probe ... FAILED\ntest result: FAILED. 0 passed; 1 failed;\n"
        def check(text, inverted):
            return evaluate(101 if inverted else 0, text, f"252 {str(inverted).lower()} true",
                            252, "probe", inverted, ["refusal"], "refusal")
        self.assertEqual(check(ok * 3, False), "pass")
        self.assertEqual(check(fail * 2, True), "detected")
        self.assertEqual(check(ok * 2, False), "test-missing")
        self.assertEqual(check(fail, True), "test-missing")
        self.assertEqual(check(ok + fail, True), "unexpected-exit")
        self.assertEqual(check(fail * 3, True), "test-missing")
        self.assertEqual(evaluate(0, ok * 3, "252 true true", 252, "probe", True, ["refusal"]), "pass")

    def test_addon_requires_emitted_failure_and_one_matching_result(self):
        def classify(text):
            return evaluate(1, text, "12 true true", 12, "selected", True, ["intended", "Received: 4"])

        report = "(fail) suite > selected [1.50ms]\n 0 pass\n 1 fail\n"
        diagnostic = "error: intended\nExpected: 2\nReceived: 4\n"
        self.assertEqual(classify(diagnostic + report), "detected")
        self.assertEqual(classify(diagnostic.replace("error", "E_INTERNAL") + report), "detected")
        self.assertEqual(classify("3 | // intended\nerror: unrelated\nReceived: 4\n" + report),
                         "wrong-failure")
        self.assertEqual(classify("error: unrelated\nReceived: 4\n    at intended\n" + report),
                         "wrong-failure")
        self.assertEqual(classify("error: intended\nerror: unrelated\nReceived: 4\n" + report),
                         "wrong-failure")
        self.assertEqual(classify("error: unrelated\nReceived: 4\n" + report + "error: intended\n"),
                         "wrong-failure")
        self.assertEqual(classify(diagnostic + report.replace("selected", "unselected")), "test-missing")
        self.assertEqual(classify(diagnostic + "  at worker\nerror: unrelated\n" + report), "wrong-failure")
        self.assertEqual(classify(diagnostic + "(fail) selected\n" + report), "test-missing")
        self.assertEqual(classify(diagnostic + report * 2), "test-missing")
        self.assertEqual(classify(diagnostic + report + " 1 pass\n"), "unexpected-exit")
        self.assertEqual(classify(diagnostic + report.replace("(fail)", "(pass)")), "unexpected-exit")

    def test_timeout_always_bounds_reaping_and_fails_unconfirmed_cleanup(self):
        process = Mock(pid=1234)
        process.wait.side_effect = [subprocess.TimeoutExpired("probe", 1),
                                    subprocess.TimeoutExpired("probe", 5)]
        with tempfile.TemporaryDirectory() as tmp, patch("build.subprocess.Popen", return_value=process), \
                patch("build.sys.platform", "linux"), patch("build.os.killpg", create=True) as group_kill, \
                patch("build.signal.SIGKILL", 9, create=True):
            with self.assertRaisesRegex(RuntimeError, "could not reap"):
                run(["probe"], tmp, {}, Path(tmp) / "log", 1)
        group_kill.assert_called_once_with(1234, 9)
        self.assertEqual(process.wait.call_args_list[0].args, (1,))
        self.assertEqual(process.wait.call_count, 2)
        self.assertEqual(process.wait.call_args.kwargs["timeout"], 5)

    def test_windows_failed_tree_kill_still_kills_and_reaps_direct_child(self):
        for failure in [subprocess.TimeoutExpired("taskkill", 15),
                        subprocess.CalledProcessError(1, "taskkill"), FileNotFoundError("taskkill")]:
            process = Mock(pid=1234)
            process.wait.side_effect = [subprocess.TimeoutExpired("probe", 1), 1]
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as tmp, \
                    patch("build.subprocess.Popen", return_value=process), \
                    patch("build.sys.platform", "win32"), \
                    patch("build.subprocess.run", side_effect=failure) as kill_tree:
                with self.assertRaisesRegex(RuntimeError, "tree cleanup unconfirmed"):
                    run(["probe"], tmp, {}, Path(tmp) / "log", 1)
                kill_tree.assert_called_once_with(["taskkill", "/F", "/T", "/PID", "1234"],
                                                  timeout=15, check=True)
                process.kill.assert_called_once_with()
                process.wait.assert_called_with(timeout=5)

    @unittest.skipIf(sys.platform == "win32", "POSIX process groups")
    def test_hung_child_returns_timeout_only_after_reaping(self):
        with tempfile.TemporaryDirectory() as tmp:
            children = []
            popen = subprocess.Popen

            def launch(*args, **kwargs):
                children.append(popen(*args, **kwargs))
                return children[-1]

            with patch("build.subprocess.Popen", side_effect=launch):
                result = run([sys.executable, "-c", "import time; time.sleep(60)"],
                             tmp, os.environ.copy(), Path(tmp) / "hang", 0.1)
            self.assertIsNone(result)
            self.assertLess(children[0].returncode, 0)
            with self.assertRaises(ProcessLookupError):
                os.killpg(children[0].pid, 0)

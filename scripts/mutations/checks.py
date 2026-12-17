"""Small classification controls run before building any mutation binaries."""
import os
from pathlib import Path
import sys
import tempfile
import unittest

from build import run
from run import disposition, evaluate


class RunnerChecks(unittest.TestCase):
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

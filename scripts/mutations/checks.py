"""Small classification controls run before building any mutation binaries."""
import unittest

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

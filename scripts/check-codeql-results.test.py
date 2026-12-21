"""Benign SARIF fixtures for the CodeQL severity gate."""
import copy
import hashlib
import io
import runpy
import tempfile
import unittest
from contextlib import redirect_stdout
from datetime import date
from pathlib import Path

CHECKS = runpy.run_path(str(Path(__file__).with_name("check-codeql-results.py")))
LANG = "javascript-typescript"


class CodeQLTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / "sample.js"
        self.source.write_text("let count = 1;\n", encoding="utf-8")
        self.rule = {"id": "js/sample", "properties": {"security-severity": "7.0", "tags": ["security"]}}
        location = {"physicalLocation": {
            "artifactLocation": {"uri": self.source.name},
            "region": {"startLine": 1, "startColumn": 5, "endLine": 1, "endColumn": 10}}}
        self.result = {"ruleId": "js/sample", "level": "note", "locations": [location],
                       "rule": {"id": "js/sample", "index": 0, "toolComponent": {"index": 0}},
                       "codeFlows": [{"threadFlows": [{"locations": [{"location": location}]}]}]}
        self.run = {"tool": {"driver": {"name": "CodeQL"}, "extensions": [
            {"name": "codeql/javascript-queries", "rules": [self.rule]}]},
            "automationDetails": {"id": f"/language:{LANG}/"}, "results": [self.result]}
        self.report = {"version": "2.1.0", "runs": [self.run]}
        self.policy = {"expiresOn": "2027-01-12", "findings": []}
        self.today = date(2026, 12, 12)

    def verify(self):
        with redirect_stdout(io.StringIO()):
            CHECKS["gate"](self.report, LANG, self.policy, self.today, self.root)

    def review(self):
        item = {"alert": 1, "rule": "js/sample", "path": self.source.name, "region": [1, 5, 1, 10],
                "score": "7.0", "sourceSha256": hashlib.sha256(b"let count = 1;\n").hexdigest(),
                "flowsSha256": hashlib.sha256(b'[[["sample.js",1,5,1,10]]]').hexdigest()}
        self.policy["findings"].append(item)

    def test_scored_results_ignore_display_level_and_host_suppressions(self):
        self.result["suppressions"] = [{"kind": "external"}]
        for score in ["7.0", "9.0", "10.0"]:
            with self.subTest(score=score):
                self.rule["properties"]["security-severity"] = score
                with self.assertRaisesRegex(ValueError, "unreviewed or expired"):
                    self.verify()
        self.run["results"] = []
        self.verify()

    def test_below_threshold_and_nonsecurity_results(self):
        self.run["tool"]["extensions"][0]["rules"].append(
            {"id": "js/another-rule", "properties": {"security-severity": "9.0"}})
        self.rule["properties"]["security-severity"] = "6.9"
        self.verify()
        self.rule["properties"] = {"tags": ["maintainability"]}
        self.verify()
        self.rule["properties"] = {"tags": ["security"]}
        with self.assertRaisesRegex(ValueError, "missing security severity"):
            self.verify()

    def test_incremental_missing_or_inconsistent_results_fail(self):
        self.run["properties"] = {"incrementalMode": "diff-informed"}
        with self.assertRaisesRegex(ValueError, "incremental"):
            self.verify()
        del self.run["properties"]
        self.run["tool"]["extensions"].append({"name": "codeql-action/pr-diff-range"})
        with self.assertRaisesRegex(ValueError, "incremental"):
            self.verify()
        self.run["tool"]["extensions"].pop()
        self.result["rule"]["index"] = 1
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            self.verify()
        del self.run["results"]
        with self.assertRaises(KeyError):
            self.verify()

    def test_exact_disposition_expires_and_cannot_cover_changed_source_or_data_flow(self):
        self.review()
        self.verify()
        self.today = date(2027, 1, 12)
        with self.assertRaisesRegex(ValueError, "unreviewed or expired"):
            self.verify()
        self.today = date(2027, 1, 11)
        self.result["codeFlows"] *= 2
        with self.assertRaisesRegex(ValueError, "unreviewed or expired"):
            self.verify()
        self.result["codeFlows"].pop()
        self.source.write_text("let count = 2;\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "unreviewed or expired"):
            self.verify()

    def test_same_file_or_previous_disposition_cannot_clear_a_new_result(self):
        self.review()
        self.run["results"].append(copy.deepcopy(self.result))
        with self.assertRaisesRegex(ValueError, "unreviewed or expired"):
            self.verify()
        # Keep one result and the reviewed data flow, changing only its primary region.
        self.run["results"].pop()
        self.result["locations"] = copy.deepcopy(self.result["locations"])
        self.result["locations"][0]["physicalLocation"]["region"]["startColumn"] = 6
        with self.assertRaisesRegex(ValueError, "unreviewed or expired"):
            self.verify()


if __name__ == "__main__":
    unittest.main()

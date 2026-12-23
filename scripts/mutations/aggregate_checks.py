"""Controls for combining the independent operating-system mutation jobs."""
import json
from pathlib import Path
import tempfile
import unittest

from aggregate import aggregate, supported_ids
from harness import CASES
from targets import ADDON, RUST, TARGETS

REVISION = "ab" * 20


def fixture(number):
    equivalent = number == 678
    return {
        **(dict(diagnostic=CASES[number][5],
                hashes=dict(original="a"*64, inverted="b"*64, restored="a"*64),
                exits=dict(original=0, inverted=101 if CASES[number][0].endswith(".rs") else 1,
                           restored=0)) if number in CASES else {}),
        **(dict(native_sha256="a"*64, native_revision=REVISION) if 5523 <= number <= 5544 else {}),
        "id": number,
        "revision": REVISION,
        "structural": 1501 <= number <= 1505,
        "contained": number in (40, 161, 260, 261, 262) or 482 <= number <= 498,
        "host": "win32" if number in (252, 393) else "linux",
        "target": TARGETS[number][0],
        "test": RUST[number][0] if number in RUST else ADDON[number][1],
        "phases": {"original": "pass", "inverted": "pass" if equivalent else "detected",
                   "restored": "pass"},
        "disposition": "equivalent" if equivalent else "killed",
    }


class AggregateChecks(unittest.TestCase):
    def test_executable_workflow_routes(self):
        from workflow_contract import verify
        from aggregate import REQUIRED, supported_ids
        import ast
        import run as runner
        import sys
        from unittest.mock import patch
        root = Path(__file__).resolve().parents[2]
        inventory = json.loads((root / "scripts/mutations/workflow-ids.json").read_text())
        routes = [("windows-latest" if name.startswith("Windows-") else "ubuntu-24.04",
                   name.split("-", 1)[1]) for name in inventory]
        workflow = (root / ".github/workflows/mutations.yml").read_text()
        verify(workflow, routes)
        all_ids = []
        for name, ids in inventory.items():
            host, shard = name.split("-", 1)
            supported = supported_ids("win32" if host == "Windows" else "linux")
            # A native probe rebuilds the test binary for each control
            # and the inversion. Bound work without relaxing any timeout.
            native = [i for i in ids if i in CASES and CASES[i][3] == "native"]
            self.assertLessEqual(len(native), 6, name)
            expected = set(ids)
            self.assertEqual(len(ids), len(expected))
            class Selected(Exception):
                pass
            captured = []
            def intercept(_self, _suite):
                frame = sys._getframe(1)
                self.assertEqual(frame.f_code.co_name, "main")
                captured.extend(frame.f_locals["ids"])
                raise Selected
            import contextlib, io
            with contextlib.redirect_stdout(io.StringIO()), patch.object(sys, "argv", ["run.py", "--shard", shard]), \
                 patch.object(runner, "supported_ids", return_value=supported), \
                 patch.object(unittest.TextTestRunner, "run", intercept):
                with self.assertRaises(Selected):
                    runner.main()
            self.assertEqual(set(captured), expected, name)
            self.assertEqual(len(captured), len(expected), name)
            all_ids.extend(ids)
        self.assertEqual(len(all_ids), len(set(all_ids)))
        self.assertEqual(set(all_ids), REQUIRED)
        plan = (root / "docs/TESTPLAN.md").read_text()
        self.assertIn(f"selects {len(REQUIRED)} probes", plan)
        self.assertIn(f"{len(REQUIRED) - 1} detected mutations and this one equivalent case", plan)
        tree = ast.parse((root / "scripts/mutations/run.py").read_text())
        loops = [n for n in ast.walk(tree) if isinstance(n, ast.For)
                 and isinstance(n.target, ast.Name) and n.target.id == "group"
                 and isinstance(n.iter, ast.Tuple)]
        self.assertEqual(len(loops), 1)
        groups = [ast.literal_eval(x) for x in loops[0].iter.elts]
        self.assertEqual(len(groups), len(set(groups)))
        for ids in inventory.values():
            for number in ids:
                self.assertIn(runner.kind(number), groups)
        for old, new, diagnostic in [
            ("          - { os: ubuntu-24.04, shard: wasm-fixtures }",
             "          # - { os: ubuntu-24.04, shard: wasm-fixtures }", "matrix routes"),
            ("--shard ${{ matrix.shard }} --output", "--shard core --output", "probe routing"),
            ("evidence/probes-Linux-rust-pool ", "# evidence/probes-Linux-rust-pool ", "reconcile artifact routes"),
            ("-attempt-${{ github.run_attempt }}", "", "upload contract"),
            ("select_attempts.py", "skip.py", "stage latest attempts"),
            ("    needs: probes", "    needs: other", "reconcile dependency"),
            ("ref: ${{ github.event.pull_request.head.sha || github.sha }}",
             "ref: development", "checkout revision"),
            ("      - run: python -m pip install -r scripts/mutations/requirements.txt",
             "      - if: false\n        run: python -m pip install -r scripts/mutations/requirements.txt", "Python dependency order"),
            ("      - name: Check both ledgers against the checked-out revision",
             "      - if: false\n        name: Check both ledgers against the checked-out revision", "reconcile step order"),
        ]:
            with self.subTest(diagnostic=diagnostic):
                self.assertGreater(workflow.count(old), 0)
                with self.assertRaisesRegex(ValueError, diagnostic):
                    verify(workflow.replace(old, new, 1), routes)
        verify(workflow, routes)

    def test_attempt_selection_is_numeric_complete_and_independent_of_outcome(self):
        from select_attempts import stage
        root = self.directories[0]
        dest = root.parent / "staged"
        for shard, number, outcome in [
            ("a", 9, "pass"), ("a", 10, "fail"),
            ("b", 1, "fail"), ("b", 2, "pass"), ("c", 1, "pass"),
        ]:
            entry = root / f"probes-{shard}-attempt-{number}"
            entry.mkdir()
            (entry / "results.jsonl").write_text(outcome)
        expected = {"probes-a", "probes-b", "probes-c"}
        with self.assertRaisesRegex(ValueError, "missing shards"):
            stage(root, dest, expected | {"probes-d"})
        with self.assertRaisesRegex(ValueError, "unexpected shard"):
            stage(root, dest, expected - {"probes-c"})
        stage(root, dest, expected)
        self.assertEqual([(dest / name / "results.jsonl").read_text()
                          for name in sorted(expected)], ["fail", "pass", "pass"])

    def test_neighbors_shard_and_native_identity(self):
        import run as runner
        from aggregate import validate_row
        workflow = Path(".github/workflows/mutations.yml").read_text()
        self.assertEqual({n for n in CASES if runner.kind(n) == "neighbors"}, set(range(5523, 5545)))
        self.assertEqual(workflow.count("shard: neighbors }"), 1)
        self.assertEqual(workflow.count("evidence/probes-Linux-neighbors "), 1)
        row = fixture(5523)
        validate_row(row, REVISION)
        for key in ("native_sha256", "native_revision"):
            with self.assertRaisesRegex(ValueError, "native build identity"):
                validate_row({**row, key: "invalid"}, REVISION)

    def test_split_shards_cover_original_routes(self):
        import run as runner
        from split_shards import SPLITS
        from unittest.mock import patch
        workflow = Path(".github/workflows/mutations.yml").read_text()
        plan = Path("docs/TESTPLAN.md").read_text()
        for base in ("evidence", "rust-line", "rust-wasm", "harness", "rust-snapshot", "rust-wire", "engine-pairs", "rust-tls", "rust-wait"):
            a, b = SPLITS[base], SPLITS[base + "-b"]
            self.assertFalse(a & b)
            remaining = {k: v for k, v in SPLITS.items() if k not in (base, base + "-b")}
            with patch.object(runner, "SPLITS", remaining):
                original = {n for n in CASES if runner.kind(n) == base}
            self.assertEqual(a | b, original)
            for shard, ids in ((base, a), (base + "-b", b)):
                self.assertEqual({n for n in CASES if runner.kind(n) == shard}, ids)
                self.assertEqual(workflow.count("shard: " + shard + " }"), 1)
                for text in (workflow, plan):
                    self.assertEqual(text.count("evidence/probes-Linux-" + shard + " "), 1)
        self.assertIn("matrix.shard == 'engine-pairs-b'", workflow)

    def test_native_shard_partition_and_artifact_coverage(self):
        import re
        import run as runner
        workflow = Path(".github/workflows/mutations.yml").read_text()
        plan = Path("docs/TESTPLAN.md").read_text()
        expected = {
            "rust-pool": set(range(5565, 5597)),
            "rust-cadence-a": set(range(5501, 5505)),
            "rust-cadence-b": set(range(5505, 5508)),
            "rust-owner-a": {3401, 3402, 5545, 5546, 5547},
            "rust-batch": {3370, 3371, 3372, 3373, 3374, 3400},
            "rust-owner-b": set(range(5548, 5551)),
            "rust-owner-c": set(range(5551, 5554)),
            "rust-owner-d": {3405, 5554, 5555, 5556, 5564},
            "rust-lifecycle": {2874, 2875, 3310, 3311, 3312, 3403},
            "rust-native-1": {1883, 1884, 2257, 2258, 2277, 2278},
            "rust-native-2": {2633, 2635, 2636, 3171, 3175, 3336},
            "rust-native-3": {3404, 3646, 3676, 3677, 4054, 4055},
            "rust-native-4": {2878, 4406, 4407, 4766, 4767},
            "rust-writes-a": set(range(1949, 1953)),
            "rust-writes-b": {1953, 2281, 2282, 2283},
        }
        for shard, ids in expected.items():
            import pool_cases
            actual = {n for n in CASES.keys() | pool_cases.TARGETS.keys() if runner.kind(n) == shard}
            self.assertEqual(actual, ids)
            self.assertEqual({n for n in runner.REQUIRED if runner.selection_shard(n) == shard}, ids)
            self.assertTrue(all(n in pool_cases.TARGETS or CASES[n][3] == "native" for n in ids))
            self.assertEqual(len(re.findall(r"shard: " + shard + r" \}", workflow)), 1)
            artifact = "evidence/probes-Linux-" + shard
            self.assertEqual(workflow.count(artifact + " "), 1)
            self.assertEqual(plan.count(artifact + " "), 1)
        self.assertEqual(
            set.union(*expected.values()),
            set(range(1949, 1954)) | set(range(2281, 2284)) | set(range(5501, 5508))
            | set(range(5545, 5557)) | set(range(5564, 5597)) | set(range(3370, 3375))
            | set(range(3400, 3406)) | {2874, 2875, 3310, 3311, 3312}
            | {1883, 1884, 2257, 2258, 2277, 2278, 2633, 2635, 2636, 3171, 3175, 3336}
            | {2878, 3646, 3676, 3677, 4054, 4055, 4406, 4407, 4766, 4767},
        )

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directories = [Path(tmp.name) / host for host in ("linux", "win32")]
        for directory in self.directories:
            directory.mkdir()
        self.rows = {i: fixture(i) for i in TARGETS}

    def write(self):
        for directory in self.directories:
            with (directory / "results.jsonl").open("w", encoding="utf-8") as file:
                for row in self.rows.values():
                    if row["host"] == directory.name:
                        print(json.dumps(row), file=file)

    def test_complete_ledgers_in_reverse_order(self):
        self.write()
        results = aggregate(REVISION, reversed(self.directories))
        self.assertEqual(len(results), 2778)
        self.assertEqual([r["id"] for r in results], sorted(TARGETS))
        self.assertEqual([r["id"] for r in results if r["disposition"] == "equivalent"], [678])

    def test_structural_detection_cannot_be_counted_as_execution(self):
        self.rows[1501]["structural"] = False
        self.write()
        with self.assertRaisesRegex(ValueError, "incorrect structural classification"):
            aggregate(REVISION, self.directories)

    def test_harness_requires_causal_evidence(self):
        for field in ("diagnostic", "hashes", "exits"):
            del self.rows[1801][field]
            self.write()
            with self.assertRaisesRegex(ValueError, "1801: missing"):
                aggregate(REVISION, self.directories)
            self.rows[1801] = fixture(1801)

    def test_platform_partition(self):
        self.assertEqual(supported_ids("win32"), {252, 393})
        self.assertEqual(supported_ids("linux") - supported_ids("darwin"), {389, 390, 535, 3604, *range(3720, 3725), 5620, 5621, 5742, 5758})
        self.assertEqual(supported_ids("unknown"), set())

    def test_missing_case_or_duplicate_job(self):
        self.write()
        with self.assertRaisesRegex(ValueError, "duplicate mutation ID"):
            aggregate(REVISION, self.directories * 2)
        del self.rows[252]
        self.write()
        with self.assertRaisesRegex(ValueError, "missing mutation IDs.*252"):
            aggregate(REVISION, self.directories)

    def test_substituted_identity_or_invalid_host(self):
        for number, field, value, message in (
            (12, "revision", "cd" * 20, "wrong revision"),
            (65, "test", "different TLS test", "incorrect target or test"),
            (389, "target", "different.rs", "incorrect target or test"),
            (252, "host", "linux", "unsupported host"),
            (535, "host", "win32", "unsupported host"),
            (150, "id", 150.0, "unknown mutation ID"),
            (161, "contained", False, "incorrect containment classification"),
        ):
            with self.subTest(number=number, field=field):
                self.rows[number][field] = value
                self.write()
                with self.assertRaisesRegex(ValueError, message):
                    aggregate(REVISION, self.directories)
                self.rows[number] = fixture(number)

    def test_phase_and_verdict_must_agree(self):
        for number, phase, value in ((275, "original", "abort"), (722, "inverted", "timeout"),
                                     (482, "restored", "activation-missing"),
                                     (678, "inverted", "detected")):
            with self.subTest(number=number, phase=phase):
                self.rows[number]["phases"][phase] = value
                self.write()
                with self.assertRaisesRegex(ValueError, "unexpected phases"):
                    aggregate(REVISION, self.directories)
                self.rows[number] = fixture(number)
        self.rows[275]["disposition"] = "equivalent"
        self.write()
        with self.assertRaisesRegex(ValueError, "inconsistent disposition"):
            aggregate(REVISION, self.directories)

    def test_mixed_hosts_and_empty_extra_ledger(self):
        self.write()
        extra = self.directories[0].parent / "darwin"
        extra.mkdir()
        (extra / "results.jsonl").touch()
        with self.assertRaisesRegex(ValueError, "empty ledger"):
            aggregate(REVISION, [*self.directories, extra])
        self.rows[12]["host"] = "darwin"
        linux = self.directories[0] / "results.jsonl"
        with linux.open("w", encoding="utf-8") as file:
            for number in (12, 65):
                print(json.dumps(self.rows[number]), file=file)
        with self.assertRaisesRegex(ValueError, "multiple hosts"):
            aggregate(REVISION, self.directories)

    def test_contradictory_json_fields(self):
        self.write()
        with (self.directories[0] / "results.jsonl").open("a", encoding="utf-8") as file:
            print('{"phases":{"inverted":"timeout","inverted":"detected"}}', file=file)
        with self.assertRaisesRegex(ValueError, "duplicate JSON field"):
            aggregate(REVISION, self.directories)

    def test_short_revision_and_unregistered_case_are_rejected(self):
        self.write()
        with self.assertRaisesRegex(ValueError, "full lowercase commit SHA"):
            aggregate(REVISION[:8], self.directories)
        self.rows[252]["id"] = 99999
        self.write()
        with self.assertRaisesRegex(ValueError, "unknown mutation ID"):
            aggregate(REVISION, self.directories)

    def test_native_digest_drift(self):
        self.rows[5524]["native_sha256"] = "b" * 64
        self.write()
        with self.assertRaisesRegex(ValueError, "neighbors native build identity drift"):
            aggregate(REVISION, self.directories)

    def test_executable_wasm_setup(self):
        import re
        root = Path(__file__).resolve().parents[2]
        workflow = (root / ".github/workflows/mutations.yml").read_text()
        expected = {"wasm-fixtures", "engine-pairs", "engine-pairs-b"}

        def condition(expression):
            terms = expression.split("||")
            names = []
            for term in terms:
                match = re.fullmatch(r"\s*matrix\.shard\s*==\s*'([a-z0-9-]+)'\s*", term)
                if not match:
                    raise ValueError("unsupported shard condition")
                names.append(match.group(1))
            if len(names) != len(set(names)) or set(names) != expected:
                raise ValueError("incorrect shard condition")

        def verify(text):
            steps = re.split(r"(?m)(?=^      - )", text)
            matches = [step for step in steps if "scripts/install-wasm-ubuntu.sh" in step]
            self.assertEqual(len(matches), 1, "WASM setup contract")
            lines = matches[0].splitlines()
            header = re.fullmatch(r"      - if:\s*(.+)", lines[0])
            self.assertIsNotNone(header, "WASM setup contract")
            try:
                condition(header.group(1))
            except ValueError as exc:
                self.fail(f"WASM setup contract: {exc}")
            self.assertEqual(lines[1].strip(), "run: |", "WASM setup contract")
            commands = []
            for line in lines[2:]:
                if not line.strip():
                    continue
                if not line.startswith("          "):
                    break
                command = line[10:]
                if command.startswith("#"):
                    continue
                commands.append(command)
            self.assertEqual(commands, ["rustup target add wasm32-unknown-unknown",
                                        "bash scripts/install-wasm-ubuntu.sh",
                                        "cargo install wasm-bindgen-cli --version 0.2.121 --locked"], "WASM setup contract")

        verify(workflow)
        condition(" matrix.shard=='engine-pairs-b' || matrix.shard == 'wasm-fixtures' || matrix.shard=='engine-pairs' ")
        for bad in ("false && matrix.shard == 'wasm-fixtures'", "matrix.shard == 'engine-pairs'",
                    "matrix.shard == 'wasm-fixtures' || matrix.shard == 'wasm-fixtures'"):
            with self.assertRaises(ValueError):
                condition(bad)

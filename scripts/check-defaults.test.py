"""Mutation controls for the production defaults gate."""
import copy
import re
import runpy
import unittest
from pathlib import Path

gate = runpy.run_path(str(Path(__file__).with_name("check-defaults.py")))
scan, compare = gate["scan"], gate["compare"]
decode, digest = gate["decode"], gate["digest"]
entries = decode(Path("docs/defaults/registry.json").read_bytes())
sources = gate["files"]()


def note(row, decision="registered"):
    return dict(digest=digest(row), decision=decision,
                reason="The listener budget changed to limit aggregate session state.")


class Register(unittest.TestCase):
    def test_current(self):
        gate["check_entries"](entries, sources)
        self.assertEqual(scan(sources), decode(Path("docs/defaults/inventory.json").read_bytes()))

    def test_changed_declaration_and_regenerated_inventory(self):
        changed = dict(sources)
        path, expression = entries[0]["anchors"][0]
        changed[path] = changed[path].replace(expression.encode(), b"maxSessions: 50,")
        self.assertNotEqual(scan(changed), scan(sources))
        with self.assertRaisesRegex(ValueError, "source expression"):
            gate["check_entries"](entries, changed)

    def test_wrong_value_or_incomplete_context(self):
        for field in ("effective", "origin", "tradeoff", "confidence", "workload"):
            item = copy.deepcopy(entries[0])
            item[field] = "0" if field == "effective" else ""
            message = {"effective": "documented value disagrees with implementation",
                       "confidence": "invalid classification"}.get(field, f"missing {field}")
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, message):
                gate["check_entries"]([item], sources)

    def test_introduction_does_not_hide_later_drift(self):
        # The PR may contain the introduction and subsequent product edits.
        # Use the audited parent so this check is independent of branch names.
        git = gate["git"]
        self.assertIn(gate["INTRODUCTION"], git("rev-list", "HEAD").decode().splitlines())
        baseline = gate["START"]
        current = decode(git("show", gate["INTRODUCTION"] + ":docs/defaults/inventory.json"))
        initial = decode(git("show", gate["INTRODUCTION"] + ":docs/defaults/registry.json"))
        notes = {}
        gate["check_baseline"](baseline, current, initial, notes)
        current["crates/native/src/unknown.rs"] = {"sha256": "0"*64}
        with self.assertRaisesRegex(ValueError, r"^file/crates/native/src/unknown\.rs: supply a new specific explanation$"):
            gate["check_baseline"](baseline, current, initial, notes)

    def test_duplicates(self):
        with self.assertRaisesRegex(ValueError, "duplicate or empty id"):
            gate["check_entries"]([entries[0]] * 2, sources)
        with self.assertRaisesRegex(ValueError, "^duplicate key a$"):
            decode('{"a":1,"a":2}')

    def test_new_unregistered_fallback_and_new_files(self):
        for path in ("crates/native/src/new.rs", "crates/wasm/src/internal.rs",
                     "packages/webtransport/src/new.ts", "vendor/new/src/quic.rs",
                     "other/Cargo.lock", "scripts/check-defaults.py",
                     ".github/workflows/test.yml"):
            self.assertTrue(gate["covered"](path))
            key = "file/" + path
            record = scan({path: b"let cap = option.unwrap_or(777);"})[path]
            self.assertIn("sha256", record)
            if path.endswith((".ts", ".rs")):
                self.assertTrue(record["candidates"])
            with self.assertRaisesRegex(ValueError, re.escape(f"{key}: supply a new specific explanation")):
                compare({}, {key: record}, {}, {})
            with self.assertRaisesRegex(ValueError, "no changed register"):
                compare({}, {key: record}, {key: note(record)}, {})

    def test_deletion_and_rename(self):
        a, b = "file/old", "file/new"
        with self.assertRaisesRegex(ValueError, "file/old: supply a new specific explanation"):
            compare({a: 1}, {b: 1}, {b: note(1, "no-default")}, {})
        compare({a: 1}, {}, {a: note(None, "removed")}, {})

    def test_reused_explanation_and_digest(self):
        key = "file/source"
        old = {key: note(1, "no-default")}
        with self.assertRaisesRegex(ValueError, "digest"):
            compare({key: 1}, {key: 2}, old, {})
        with self.assertRaisesRegex(ValueError, "explanation"):
            compare({key: 1}, {key: 2}, {key: note(2, "no-default")}, old)

    def test_positive_review_and_stale_justification(self):
        a, b = "file/implementation", "id/limit"
        old = {a: 1, b: dict(justification="Previously measured value")}
        item = dict(anchors=[["implementation", "cap = 2"]], justification="New workload")
        new = {a: 2, b: item}
        notes = {a: note(2), b: note(item)}
        notes[b]["reason"] = "The new per-stream bound matches the connection memory model."
        compare(old, new, notes, {})
        old[b]["justification"] = item["justification"]
        with self.assertRaisesRegex(ValueError, "justification"):
            compare(old, new, notes, {})

    def test_evidence_stales_on_methodology_or_dependency_change(self):
        item = copy.deepcopy(entries[0])
        item["confidence"] = "partial"
        old = scan({"tools/load/campaign.ts": b"run(5)", "Cargo.lock": b"old"})
        item["calibration"] = dict(fingerprint=digest(old), runtime="Bun 1.5.0",
                                   allocator="glibc", method="cold", platform="Linux",
                                   revision=item["origin"], artifact="a" * 64)
        gate["freshness"]([item], old)
        for key in old:
            self.assertTrue(gate["covered"](key))
            with self.assertRaisesRegex(ValueError, "stale evidence"):
                gate["freshness"]([item], {**old, key: {"sha256": "new"}})

    def test_missing_base(self):
        with self.assertRaisesRegex(ValueError, "invalid comparison base"):
            gate["check_baseline"]("", {}, [], {})


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""Check reviewed defaults and require an explanation for every changed source.

Run from the checkout root. --snapshot prints proposed inventory data only.
It cannot create decisions, change the register or approve a source change.
"""
import argparse
import ast
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

START = "59dc99adff6015f5791025292459b6bca470238a"
ROOT = "docs/defaults/"
GUARDS = {".github/workflows/test.yml", "scripts/check-defaults.py",
          "scripts/check-defaults.test.py"}
ROOTS = ("crates/native/", "crates/wasm/", "packages/webtransport/src/",
         "vendor/", ".cargo/", "tools/load/", "tools/bench/",
         "crates/reference/", "scripts/bench/", ".github/actions/")
MANIFESTS = {"Cargo.toml", "Cargo.lock", "package.json", "bun.lock",
             "bun.lockb", "rust-toolchain.toml", "rust-toolchain"}
HEX = re.compile("[0-9a-f]{40}")
# A discovery aid. The complete file digest below also covers expressions
# without these patterns, macro expansions, manifests and new files.
CANDIDATE = re.compile(
    r"\bconst\s+[A-Z][A-Z_0-9]*\b|\?\?|\.unwrap_or(?:_else|_default)?\("
    r"|\.worker_threads\(|\bhighWaterMark\s*:|\bdefault\s*\("
    r"|^\s*\w+\s*:\s*(?:[0-9]|true\b|false\b)|\b(?:channel|with_capacity)\(")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"duplicate key {key}")
        result[key] = value
    return result


def decode(raw):
    return json.loads(raw, object_pairs_hook=unique)


def git(*args):
    return subprocess.check_output(["git", *args])


def covered(path):
    return (path.startswith(ROOTS) or path in GUARDS or
            path == ".github/release-toolchain.json" or
            Path(path).name in MANIFESTS)


def files():
    paths = git("ls-files", "-z", "--cached", "--others",
                "--exclude-standard").decode().split("\0")
    result = {}
    for name in sorted(set(paths)):
        if not covered(name):
            continue
        p = Path(name)
        require(not p.is_symlink(), f"unsupported symlink {name}")
        if p.is_file():
            result[name] = p.read_bytes()
    return result


def scan(sources):
    snapshot = {}
    for path, content in sorted(sources.items()):
        row = {"sha256": hashlib.sha256(content).hexdigest()}
        if path.endswith((".ts", ".rs", ".js", ".mjs")):
            matches = []
            for line in content.decode().splitlines():
                line = line.strip()
                if not line.startswith(("//", "*")) and CANDIDATE.search(line):
                    matches.append(line)
            if matches:
                row["candidates"] = matches
        snapshot[path] = row
    return snapshot


def nonempty(value, minimum=1):
    return isinstance(value, str) and len(value.strip()) >= minimum


def numeric(expression):
    """Evaluate only the literal arithmetic used in the reviewed declarations."""
    def value(node):
        if isinstance(node, ast.Constant) and type(node.value) is int:
            return node.value
        if isinstance(node, ast.BinOp):
            left, right = value(node.left), value(node.right)
            if isinstance(node.op, ast.Mult):
                return left * right
            if isinstance(node.op, ast.LShift) and 0 <= right <= 63:
                return left << right
        raise ValueError(f"unrecognised numeric expression: {expression}")
    return str(value(ast.parse(expression, mode="eval").body))


def literal(line):
    if ".worker_threads(" in line:
        return line.split(".worker_threads(")[1].split(")")[0]
    for sep in ("??", "=", ":"):
        if sep in line:
            return line.rsplit(sep, 1)[1].strip().rstrip(";,")
    raise ValueError(f"unrecognised declaration: {line}")


def check_entries(entries, sources):
    require(isinstance(entries, list) and entries, "empty registry")
    by_id = {}
    for item in entries:
        key = item["id"]
        require(nonempty(key) and key not in by_id, f"duplicate or empty id {key}")
        by_id[key] = item
        for field in ("scope", "units", "effective", "origin", "motivation",
                      "justification", "tradeoff", "trigger", "workload",
                      "environment", "network", "evidence"):
            require(nonempty(item.get(field), 12 if field in (
                "motivation", "justification", "tradeoff", "trigger") else 1),
                f"{key}: missing {field}")
        require(item["class"] in ("protocol", "resource", "security", "performance")
                and item["kind"] in ("tunable", "invariant", "derived")
                and item["confidence"] in ("validated", "partial", "uncalibrated"),
                f"{key}: invalid classification")
        require(HEX.fullmatch(item["origin"]), f"{key}: origin must be full SHA")
        require(item["evidence"] in sources, f"{key}: untracked evidence")
        require(item["anchors"], f"{key}: missing anchor")
        for path, expression in item["anchors"]:
            require(nonempty(expression) and path in sources and
                    sources[path].decode().count(expression) == 1,
                    f"{key}: missing or ambiguous source expression in {path}")
        path, expression = item["anchors"][0]
        require(item["evidence"] == path, f"{key}: evidence must identify the declaration")
        if item["kind"] != "derived":
            require(numeric(literal(expression)) == item["effective"],
                    f"{key}: documented value disagrees with implementation")
    return by_id


def compare(before, after, notes, old_notes):
    changed = {k for k in before.keys() | after.keys() if before.get(k) != after.get(k)}
    seen = set()
    for key in sorted(changed):
        note = notes.get(key, {})
        reason = note.get("reason")
        require(nonempty(reason, 32) and reason not in seen and
                reason != old_notes.get(key, {}).get("reason"),
                f"{key}: supply a new specific explanation")
        seen.add(reason)
        require(note.get("digest") == digest(after.get(key)),
                f"{key}: stale review digest")
        require(note.get("decision") in ("registered", "no-default", "removed"),
                f"{key}: missing disposition")
        require((note["decision"] == "removed") == (key not in after),
                f"{key}: invalid removal")
        if key.startswith("id/") and key in after:
            require(note["decision"] == "registered" and
                    (key not in before or
                     before[key]["justification"] != after[key]["justification"]),
                    f"{key}: update justification")
        if key.startswith("file/") and note["decision"] == "registered":
            require(any(k.startswith("id/") and k in after and
                        any(p == key[5:] for p, _ in after[k]["anchors"])
                        for k in changed), f"{key}: no changed register entry")


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True,
                                     separators=(",", ":")).encode()).hexdigest()


def index(snapshot, entries):
    return {**{"file/" + k: v for k, v in snapshot.items()},
            **{"id/" + item["id"]: item for item in entries}}


def check_baseline(base, snapshot, entries, notes):
    require(HEX.fullmatch(base) and base != "0"*40, "invalid comparison base")
    git("cat-file", "-e", base + "^{commit}")
    def prior(name):
        return decode(git("show", base + ":" + ROOT + name + ".json"))
    if not git("ls-tree", base, "--", ROOT):
        # The existing branch and its ancestors can introduce this registry
        # only with the exact production content audited at START.
        git("merge-base", "--is-ancestor", base, START)
        git("merge-base", "--is-ancestor", START, "HEAD")
        originals = {}
        for record in git("ls-tree", "-r", "-z", START).split(b"\0"):
            if not record:
                continue
            meta, name = record.decode().split("\t", 1)
            if covered(name) and name not in GUARDS:
                originals[name] = meta.split()[2]
        current = {name: raw for name, raw in files().items() if name not in GUARDS}
        require(originals.keys() == current.keys(), "bootstrap file set changed")
        with subprocess.Popen(["git", "cat-file", "--batch"], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE) as blobs:
            for name, oid in originals.items():
                blobs.stdin.write((oid + "\n").encode())
                blobs.stdin.flush()
                _, kind, length = blobs.stdout.readline().split()
                require(kind == b"blob" and blobs.stdout.read(int(length)) == current[name]
                        and blobs.stdout.read(1) == b"\n", f"bootstrap source drift: {name}")
            blobs.stdin.close()
        return
    compare(index(prior("inventory"), prior("registry")), index(snapshot, entries),
            notes, prior("reviews"))


def freshness(entries, snapshot):
    fingerprint = digest(snapshot)
    for entry in entries:
        if entry["confidence"] == "uncalibrated":
            continue
        key = entry["id"]
        proof = entry.get("calibration", {})
        require(proof.get("fingerprint") == fingerprint,
                f"{key}: stale evidence, revalidate or mark uncalibrated")
        for field in ("runtime", "allocator", "method", "platform", "revision", "artifact"):
            require(nonempty(proof.get(field)), f"{key}: missing calibration {field}")
        require(HEX.fullmatch(proof["revision"]) and
                re.fullmatch("[0-9a-f]{64}", proof["artifact"]),
                f"{key}: immutable artifact and revision required")
    return fingerprint


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base")
    parser.add_argument("--snapshot", action="store_true")
    args = parser.parse_args()
    sources = files()
    snapshot = scan(sources)
    if args.snapshot:
        print(json.dumps(snapshot, indent=2))
        return
    def load(name):
        return decode(Path(ROOT + name + ".json").read_bytes())
    registered = load("inventory")
    for path in sorted(registered.keys() | snapshot.keys()):
        require(registered.get(path) == snapshot.get(path),
                f"{path}: production inventory changed")
    entries, notes = load("registry"), load("reviews")
    check_entries(entries, sources)
    print("Calibration input fingerprint", freshness(entries, snapshot))
    commits = {item["origin"] for item in entries}
    refs = git("rev-list", "HEAD").decode().splitlines()
    require(commits.issubset(refs), "origin missing from history")
    if args.base is not None:
        check_baseline(args.base, snapshot, entries, notes)
    print(f"Verified {len(entries)} defaults across {len(snapshot)} monitored files")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.CalledProcessError) as err:
        sys.exit(f"production defaults: {err}")

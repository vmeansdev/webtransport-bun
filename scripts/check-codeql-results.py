#!/usr/bin/env python3
"""Gate the CodeQL action's full-analysis SARIF independently of GitHub alert state."""

import hashlib
import json
import sys
from datetime import datetime, timezone
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
POLICY = ROOT / ".github/codeql/reviewed-findings.json"
LANGUAGES = {"javascript-typescript": "javascript", "rust": "rust"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def source_digest(path):
    # Git checkouts on Windows may use CRLF.
    return sha256(path.read_text(encoding="utf-8").encode())


def rule_score(rule):
    properties = rule["properties"]
    score = properties.get("security-severity")
    if score is None:
        tags = properties.get("tags")
        require(isinstance(tags, list) and tags and "security" not in tags,
                f"{rule['id']}: missing security severity or classification")
        return Decimal(0)
    value = Decimal(str(score))
    require(value.is_finite() and 0 < value <= 10,
            f"{rule['id']}: invalid security severity {score!r}")
    return value


def rules_by_id(run, language):
    tool = run["tool"]
    driver = tool["driver"]
    require(driver["name"] == "CodeQL", "expected the CodeQL driver")
    components = [driver, *tool["extensions"]]
    require(any(c["name"] == f"codeql/{LANGUAGES[language]}-queries" for c in components),
            "missing the matrix language's CodeQL query pack")
    require(not any(c["name"] == "codeql-action/pr-diff-range" for c in components)
            and not run.get("properties", {}).get("incrementalMode"),
            "expected full analysis, received an incremental report")
    rules = {}
    for component_index, component in enumerate(components):
        for index, rule in enumerate(component.get("rules", [])):
            id_ = rule["id"]
            require(id_ and id_ not in rules, f"missing or duplicate rule id {id_!r}")
            rules[id_] = (component_index - 1, index, rule_score(rule))
    require(any(score >= 7 for _, _, score in rules.values()),
            "no high-severity security rules in the analyzed suite")
    return rules


def result_rule(result, rules):
    reference = result.get("rule", {})
    id_ = result.get("ruleId", reference.get("id"))
    require(id_ in rules, f"result references an unknown rule {id_!r}")
    component, index, score = rules[id_]
    require(reference.get("id", id_) == id_ and reference.get("index", index) == index,
            f"{id_}: inconsistent result rule reference")
    if "ruleIndex" in result:
        require(component == -1 and result["ruleIndex"] == index,
                f"{id_}: inconsistent driver rule index")
    if "toolComponent" in reference:
        require(reference["toolComponent"]["index"] == component,
                f"{id_}: inconsistent extension rule index")
    return id_, score


def location(run, physical):
    artifact = physical["artifactLocation"]
    if "uri" not in artifact:
        index = artifact["index"]
        require(type(index) is int and index >= 0, "invalid artifact index")
        artifact = run["artifacts"][index]["location"]
    region = physical["region"]
    start = region["startLine"]
    return (artifact["uri"], start, region.get("startColumn", 0),
            region.get("endLine", start), region.get("endColumn", 0))


def flow_digest(run, result):
    # Bind reviewed data flows to every source-to-sink location, independently
    # of the ordering among flows or fingerprints added at upload time.
    paths = []
    for flow in result.get("codeFlows", []):
        for thread in flow["threadFlows"]:
            paths.append([location(run, x["location"]["physicalLocation"])
                          for x in thread["locations"]])
    return sha256(json.dumps(sorted(paths), separators=(",", ":")).encode())


def gate(report, language, policy, today, root):
    require(report["version"] == "2.1.0" and len(report["runs"]) == 1,
            "expected one SARIF 2.1.0 run per matrix language")
    run = report["runs"][0]
    require(run["automationDetails"]["id"].rstrip("/") == f"/language:{language}",
            "SARIF category differs from the workflow matrix language")
    for invocation in run.get("invocations", []):
        require(invocation.get("executionSuccessful") is not False, "CodeQL invocation failed")
    rules = rules_by_id(run, language)
    results = run["results"]
    require(isinstance(results, list), "missing CodeQL results array")

    # Open only paths from the previously reviewed policy in this checkout.
    reviewed = {(item["rule"], item["path"], *item["region"]): item for item in policy["findings"]}
    require(len(reviewed) == len(policy["findings"]), "duplicate CodeQL finding disposition")
    expiry = datetime.strptime(policy["expiresOn"], "%Y-%m-%d").date()
    used = set()
    blocked = []
    for result in results:
        rule, score = result_rule(result, rules)
        if score < 7:
            continue
        locations = result["locations"]
        require(locations, f"{rule}: missing primary finding location")
        site = location(run, locations[0]["physicalLocation"])
        key = (rule, *site)
        item = reviewed.get(key)
        if (item and key not in used and len(locations) == 1 and today < expiry
                and score == Decimal(item["score"])
                and source_digest(root / item["path"]) == item["sourceSha256"]
                and flow_digest(run, result) == item["flowsSha256"]
                and (rule != "rust/access-invalid-pointer"
                     or source_digest(root / "Cargo.lock") == policy["napiCargoLockSha256"])):
            used.add(key)
            print(f"Reviewed #{item['alert']}: {rule} at {site[0]}:{site[1]} until {expiry}")
        else:
            blocked.append(f"{rule} ({score}) at {site[0]!r}:{site[1]}")
    if blocked:
        raise ValueError("unreviewed or expired high/critical findings:\n" + "\n".join(blocked))
    print(f"CodeQL {language}: checked {len(results)} results, {len(used)} reviewed findings")


def main():
    directory, language = sys.argv[1:]
    require(directory and language in LANGUAGES, "missing SARIF directory or invalid language")
    files = sorted(Path(directory).glob("*.sarif"))
    expected = Path(directory) / f"{LANGUAGES[language]}.sarif"
    require(files == [expected] and expected.is_file() and not expected.is_symlink(),
            f"expected exactly one {expected.name} from the CodeQL action")
    gate(json.loads(expected.read_bytes()), language, json.loads(POLICY.read_bytes()),
         datetime.now(timezone.utc).date(), ROOT)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, IndexError, ArithmeticError, AttributeError) as error:
        sys.exit(f"CodeQL gate failed: {error}")
